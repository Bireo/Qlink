import AVFoundation
import AVKit
import GameController
import Network
import QlinkCore
import SwiftUI
import UIKit

/// The fitted clip and affine transform shared by the video layer, pointer, keymap and annotation.
struct IOSRemoteViewportGeometry {
    let stageSize: CGSize
    let fittedRect: CGRect
    let zoom: CGFloat
    let pan: CGPoint
    let keyboardY: CGFloat

    init(size: CGSize, aspect: CGFloat, zoom: CGFloat = 1, pan: CGPoint = .zero, keyboardY: CGFloat = 0) {
        let w = max(1, size.width)
        let h = max(1, size.height)
        let ratio = max(0.3, min(4.0, aspect))
        let imageW = max(1, (w / h > ratio) ? h * ratio : w)
        let imageH = max(1, (w / h > ratio) ? h : w / ratio)
        stageSize = CGSize(width: w, height: h)
        fittedRect = CGRect(x: (w - imageW) * 0.5, y: (h - imageH) * 0.5, width: imageW, height: imageH)
        self.zoom = max(1, zoom)
        self.pan = pan
        self.keyboardY = keyboardY
    }

    var shiftedClip: CGRect { fittedRect.offsetBy(dx: 0, dy: keyboardY) }

    var visibleClip: CGRect {
        let left = min(stageSize.width, max(0, shiftedClip.minX))
        let right = min(stageSize.width, max(left, shiftedClip.maxX))
        let top = min(stageSize.height, max(0, shiftedClip.minY))
        let bottom = min(stageSize.height, max(top, shiftedClip.maxY))
        return CGRect(x: left, y: top, width: right - left, height: bottom - top)
    }

    var panLimits: CGPoint {
        CGPoint(x: fittedRect.width * (zoom - 1) * 0.5, y: fittedRect.height * (zoom - 1) * 0.5)
    }

    func clampedPan(_ requested: CGPoint) -> CGPoint {
        let limits = panLimits
        return CGPoint(x: min(limits.x, max(-limits.x, requested.x)),
                       y: min(limits.y, max(-limits.y, requested.y)))
    }

    /// Preserve the normalized remote focal point when the fitted image shrinks or grows.
    func rebasedPan(from old: IOSRemoteViewportGeometry) -> CGPoint {
        clampedPan(CGPoint(x: old.pan.x * fittedRect.width / max(1, old.fittedRect.width),
                           y: old.pan.y * fittedRect.height / max(1, old.fittedRect.height)))
    }

    func screenPoint(_ norm: CGPoint) -> CGPoint {
        CGPoint(x: fittedRect.midX + (norm.x - 0.5) * fittedRect.width * zoom + pan.x,
                y: fittedRect.midY + (norm.y - 0.5) * fittedRect.height * zoom + pan.y + keyboardY)
    }

    func unzoomedPoint(_ point: CGPoint) -> CGPoint {
        CGPoint(x: (point.x - fittedRect.midX - pan.x) / zoom + fittedRect.midX,
                y: (point.y - fittedRect.midY - pan.y - keyboardY) / zoom + fittedRect.midY)
    }

    func normalizedPoint(_ point: CGPoint) -> CGPoint {
        let base = unzoomedPoint(point)
        return CGPoint(x: min(1, max(0, (base.x - fittedRect.minX) / max(1, fittedRect.width))),
                       y: min(1, max(0, (base.y - fittedRect.minY) / max(1, fittedRect.height))))
    }

    func containsVisible(_ point: CGPoint) -> Bool {
        let clip = visibleClip
        return !clip.isEmpty && point.x >= clip.minX && point.x <= clip.maxX
            && point.y >= clip.minY && point.y <= clip.maxY
    }

    func clampedScreenPoint(_ point: CGPoint) -> CGPoint {
        let clip = visibleClip
        return CGPoint(x: min(clip.maxX, max(clip.minX, point.x)),
                       y: min(clip.maxY, max(clip.minY, point.y)))
    }
}

/// Isolated cursor coordinate model so 120Hz touch moves ONLY redraw the tiny cursor arrow view.
@MainActor
private final class IOSCursorPositionModel: ObservableObject {
    @Published var norm = CGPoint(x: 0.5, y: 0.5)
}

private struct TopRoundedCornersShape: Shape {
    var radius: CGFloat = 22

    func path(in rect: CGRect) -> Path {
        let bezier = UIBezierPath(
            roundedRect: rect,
            byRoundingCorners: [.topLeft, .topRight],
            cornerRadii: CGSize(width: radius, height: radius)
        )
        return Path(bezier.cgPath)
    }
}

private struct RectClipShape: Shape {
    let rect: CGRect

    func path(in _: CGRect) -> Path {
        Path(rect)
    }
}

private struct IOSVirtualCursorOverlay: View {
    @ObservedObject var cursor: IOSCursorPositionModel
    let shapeId: Int
    let isDragging: Bool
    let size: CGSize
    let videoAspect: CGFloat
    let zoomScale: CGFloat
    let panOffset: CGPoint
    var keyboardPanY: CGFloat = 0

    var body: some View {
        let viewport = IOSRemoteViewportGeometry(size: size, aspect: videoAspect, zoom: zoomScale, pan: panOffset, keyboardY: keyboardPanY)
        let clipRect = viewport.visibleClip
        let point = viewport.clampedScreenPoint(viewport.screenPoint(cursor.norm))
        let bw = viewport.stageSize.width
        let bh = viewport.stageSize.height
        let screenX = point.x
        let screenY = point.y
        let arrow = RemoteCursorArrowView(shapeId: shapeId, isDragging: isDragging)
        let hs = arrow.hotspotOffset

        ZStack(alignment: .topLeading) {
            arrow
                .position(
                    x: screenX + hs.width,
                    y: screenY + hs.height
                )
        }
        .frame(width: bw, height: bh, alignment: .topLeading)
        .clipShape(RectClipShape(rect: clipRect))
        .transaction { $0.animation = nil }
    }
}

/// Weak trampoline preventing retain cycles between `CADisplayLink` and `IOSEdgePanDriver`.
private final class IOSEdgePanLinkProxy: NSObject {
    weak var owner: IOSEdgePanDriver?
    init(owner: IOSEdgePanDriver) { self.owner = owner }
    @objc func tick(_ link: CADisplayLink) {
        let ts = link.timestamp
        Task { @MainActor [weak owner] in
            owner?.step(timestamp: ts)
        }
    }
}

/// Frame-rate-independent elastic rubber-band edge-panning driver for zoomed-in remote desktop viewports.
@MainActor
private final class IOSEdgePanDriver: ObservableObject {
    private var displayLink: CADisplayLink? = nil
    private var lastTs: CFTimeInterval = 0
    private var currentPan: CGPoint = .zero
    private var panVelX: CGFloat = 0
    private var panVelY: CGFloat = 0
    private var cursorNorm: CGPoint = CGPoint(x: 0.5, y: 0.5)
    private var stageSize: CGSize = .zero
    private var videoAspect: CGFloat = 16.0 / 9.0
    private var zoomScale: CGFloat = 1.0
    private var keyboardPanY: CGFloat = 0
    private var isPointerDown: Bool = false
    private var onPanUpdate: ((CGPoint, CGPoint) -> Void)? = nil
    var isDriving: Bool { displayLink != nil }

    func syncExternalPan(_ pan: CGPoint, zoom: CGFloat) {
        zoomScale = zoom
        if zoom <= 1.01 {
            stop(reset: true)
            return
        }
        if !isDriving {
            stop(reset: false)
            currentPan = pan
        }
    }

    func updatePointer(
        norm: CGPoint,
        pointerDown: Bool,
        stageSize: CGSize,
        videoAspect: CGFloat,
        zoomScale: CGFloat,
        keyboardPanY: CGFloat,
        currentPanOffset: CGPoint,
        onPanUpdate: @escaping (CGPoint, CGPoint) -> Void
    ) {
        guard zoomScale > 1.01 else {
            stop(reset: true)
            return
        }
        self.cursorNorm = norm
        self.isPointerDown = pointerDown
        self.stageSize = stageSize
        self.videoAspect = videoAspect
        self.zoomScale = zoomScale
        self.keyboardPanY = keyboardPanY
        self.onPanUpdate = onPanUpdate
        if displayLink == nil {
            currentPan = currentPanOffset
            panVelX = 0
            panVelY = 0
        }
        if pointerDown && isCursorInEdgeBand(pan: currentPan) {
            ensureRunning()
        }
    }

    func endPointer() {
        isPointerDown = false
        if hypot(panVelX, panVelY) < 8.0 {
            stop(reset: false)
        }
    }

    func stop(reset: Bool) {
        displayLink?.invalidate()
        displayLink = nil
        lastTs = 0
        isPointerDown = false
        panVelX = 0
        panVelY = 0
        if reset {
            currentPan = .zero
        }
    }

    private func ensureRunning() {
        guard displayLink == nil else { return }
        lastTs = 0
        let proxy = IOSEdgePanLinkProxy(owner: self)
        let link = CADisplayLink(target: proxy, selector: #selector(IOSEdgePanLinkProxy.tick(_:)))
        if #available(iOS 15.0, *) {
            link.preferredFrameRateRange = CAFrameRateRange(minimum: 80, maximum: 120, preferred: 120)
        }
        link.add(to: .main, forMode: .common)
        displayLink = link
    }

    private func computeMetrics(pan: CGPoint) -> (
        clipLeft: CGFloat, clipRight: CGFloat, clipTop: CGFloat, clipBottom: CGFloat,
        maxPanX: CGFloat, maxPanY: CGFloat,
        marginX: CGFloat, marginY: CGFloat, screenX: CGFloat, screenY: CGFloat
    ) {
        let viewport = IOSRemoteViewportGeometry(size: stageSize, aspect: videoAspect, zoom: zoomScale, pan: pan, keyboardY: keyboardPanY)
        let clip = viewport.visibleClip
        let clipLeft = clip.minX
        let clipRight = clip.maxX
        let clipTop = clip.minY
        let clipBottom = clip.maxY
        let point = viewport.screenPoint(cursorNorm)
        let screenX = point.x
        let screenY = point.y
        let marginX = min(54.0, max(24.0, viewport.fittedRect.width * 0.08))
        let marginY = min(54.0, max(24.0, viewport.fittedRect.height * 0.10))
        let maxPanX = viewport.panLimits.x
        let maxPanY = viewport.panLimits.y
        return (clipLeft, clipRight, clipTop, clipBottom, maxPanX, maxPanY, marginX, marginY, screenX, screenY)
    }

    private func isCursorInEdgeBand(pan: CGPoint) -> Bool {
        let m = computeMetrics(pan: pan)
        return m.screenX < m.clipLeft + m.marginX || m.screenX > m.clipRight - m.marginX
            || m.screenY < m.clipTop + m.marginY || m.screenY > m.clipBottom - m.marginY
    }

    fileprivate func step(timestamp: CFTimeInterval) {
        guard displayLink != nil, zoomScale > 1.01 else {
            stop(reset: true)
            return
        }
        let dt = lastTs > 0 ? min(0.05, max(0.001, timestamp - lastTs)) : (1.0 / 60.0)
        lastTs = timestamp

        let m = computeMetrics(pan: currentPan)
        var inBandX = false
        var inBandY = false
        var targetVelX: CGFloat = 0
        var targetVelY: CGFloat = 0

        if isPointerDown {
            let zoomBoost = min(2.1, max(1.0, 0.85 + 0.35 * zoomScale))
            if m.screenX < m.clipLeft + m.marginX && currentPan.x < m.maxPanX - 0.5 {
                inBandX = true
                let u = min(1.0, max(0.0, ((m.clipLeft + m.marginX) - m.screenX) / m.marginX))
                targetVelX = (420.0 + 1130.0 * pow(u, 0.85)) * zoomBoost
            } else if m.screenX > m.clipRight - m.marginX && currentPan.x > -m.maxPanX + 0.5 {
                inBandX = true
                let u = min(1.0, max(0.0, (m.screenX - (m.clipRight - m.marginX)) / m.marginX))
                targetVelX = -(420.0 + 1130.0 * pow(u, 0.85)) * zoomBoost
            }
            if m.screenY < m.clipTop + m.marginY && currentPan.y < m.maxPanY - 0.5 {
                inBandY = true
                let u = min(1.0, max(0.0, ((m.clipTop + m.marginY) - m.screenY) / m.marginY))
                targetVelY = (420.0 + 1130.0 * pow(u, 0.85)) * zoomBoost
            } else if m.screenY > m.clipBottom - m.marginY && currentPan.y > -m.maxPanY + 0.5 {
                inBandY = true
                let u = min(1.0, max(0.0, (m.screenY - (m.clipBottom - m.marginY)) / m.marginY))
                targetVelY = -(420.0 + 1130.0 * pow(u, 0.85)) * zoomBoost
            }
        }

        let pullIn = CGFloat(1.0 - exp(-16.0 * dt))
        let coastDecay = CGFloat(exp(-12.0 * dt))
        if inBandX {
            panVelX += (targetVelX - panVelX) * pullIn
        } else {
            panVelX *= coastDecay
        }
        if inBandY {
            panVelY += (targetVelY - panVelY) * pullIn
        } else {
            panVelY *= coastDecay
        }

        if !inBandX && !inBandY && hypot(panVelX, panVelY) < 8.0 {
            stop(reset: false)
            return
        }

        var nextX = currentPan.x + panVelX * CGFloat(dt)
        var nextY = currentPan.y + panVelY * CGFloat(dt)
        if nextX >= m.maxPanX {
            nextX = m.maxPanX
            if panVelX > 0 { panVelX = 0 }
        } else if nextX <= -m.maxPanX {
            nextX = -m.maxPanX
            if panVelX < 0 { panVelX = 0 }
        }
        if nextY >= m.maxPanY {
            nextY = m.maxPanY
            if panVelY > 0 { panVelY = 0 }
        } else if nextY <= -m.maxPanY {
            nextY = -m.maxPanY
            if panVelY < 0 { panVelY = 0 }
        }

        let nextPan = CGPoint(x: nextX, y: nextY)
        let deltaPan = CGPoint(x: nextPan.x - currentPan.x, y: nextPan.y - currentPan.y)
        if hypot(deltaPan.x, deltaPan.y) > 0.05 {
            currentPan = nextPan
            if isPointerDown {
                let fitted = IOSRemoteViewportGeometry(size: stageSize, aspect: videoAspect).fittedRect
                let vidW = max(1, fitted.width)
                let vidH = max(1, fitted.height)
                cursorNorm = CGPoint(
                    x: min(1.0, max(0.0, cursorNorm.x - deltaPan.x / (vidW * zoomScale))),
                    y: min(1.0, max(0.0, cursorNorm.y - deltaPan.y / (vidH * zoomScale)))
                )
            }
            onPanUpdate?(currentPan, deltaPan)
        } else if !inBandX && !inBandY {
            stop(reset: false)
        }
    }
}

/// Safe, crash-free iOS Picture-in-Picture Coordinator (Req 13):
/// - Activates `.playback` AVAudioSession BEFORE starting PiP (required by iOS AVKit)
/// - Holds a single strong AVPictureInPictureController with proper Delegate & PlaybackDelegate
/// - Safely invokes `restoreUserInterfaceForPictureInPictureStopWithCompletionHandler` on MainActor
@MainActor
final class IOSLivePiPManager: NSObject, ObservableObject, AVPictureInPictureControllerDelegate, AVPictureInPictureSampleBufferPlaybackDelegate {
    @Published var isActive: Bool = false
    private var controller: AVPictureInPictureController?
    private weak var boundLayer: AVSampleBufferDisplayLayer?
    var onError: ((String) -> Void)?
    var onStateChanged: ((Bool) -> Void)?

    func prepare(displayLayer: AVSampleBufferDisplayLayer) {
        guard AVPictureInPictureController.isPictureInPictureSupported() else { return }
        if boundLayer === displayLayer, controller != nil { return }
        boundLayer = displayLayer
        let source = AVPictureInPictureController.ContentSource(
            sampleBufferDisplayLayer: displayLayer,
            playbackDelegate: self
        )
        let pip = AVPictureInPictureController(contentSource: source)
        pip.delegate = self
        pip.canStartPictureInPictureAutomaticallyFromInline = false
        controller = pip
    }

    func setAutoStartOnBackground(_ enabled: Bool, displayLayer: AVSampleBufferDisplayLayer) {
        guard AVPictureInPictureController.isPictureInPictureSupported() else { return }
        if enabled {
            let session = AVAudioSession.sharedInstance()
            try? session.setCategory(.playback, mode: .moviePlayback, options: [.mixWithOthers])
            try? session.setActive(true)
            prepare(displayLayer: displayLayer)
            controller?.canStartPictureInPictureAutomaticallyFromInline = true
        } else {
            controller?.canStartPictureInPictureAutomaticallyFromInline = false
        }
    }

    func start(displayLayer: AVSampleBufferDisplayLayer) {
        guard AVPictureInPictureController.isPictureInPictureSupported() else {
            onError?("当前设备暂不支持系统画中画")
            return
        }
        // iOS strictly requires an active `.playback` audio session for PiP to appear!
        let session = AVAudioSession.sharedInstance()
        try? session.setCategory(.playback, mode: .moviePlayback, options: [.mixWithOthers])
        try? session.setActive(true)

        prepare(displayLayer: displayLayer)
        guard let pip = controller else {
            onError?("小窗控制器初始化失败")
            return
        }
        if pip.isPictureInPictureActive {
            isActive = true
            onStateChanged?(true)
            return
        }
        // Allow AVKit one runloop tick to evaluate `isPictureInPicturePossible` after audio session activation
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.12) { [weak self, weak pip] in
            guard let self, let pip else { return }
            if pip.isPictureInPicturePossible {
                pip.startPictureInPicture()
            } else {
                // Retry once more after 250ms in case sampleBufferDisplayLayer just received its first frame
                DispatchQueue.main.asyncAfter(deadline: .now() + 0.25) { [weak self, weak pip] in
                    guard let self, let pip else { return }
                    if pip.isPictureInPicturePossible {
                        pip.startPictureInPicture()
                    } else {
                        self.isActive = false
                        self.onStateChanged?(false)
                        self.onError?("系统画中画暂未就绪，请等待画面渲染后重试")
                    }
                }
            }
        }
    }

    func stop() {
        isActive = false
        onStateChanged?(false)
        guard let pip = controller else { return }
        if pip.isPictureInPictureActive {
            pip.stopPictureInPicture()
        }
    }

    func teardown() {
        if let pip = controller {
            if pip.isPictureInPictureActive {
                pip.stopPictureInPicture()
            }
            pip.delegate = nil
        }
        controller = nil
        boundLayer = nil
        isActive = false
    }

    // MARK: AVPictureInPictureControllerDelegate
    nonisolated func pictureInPictureControllerWillStartPictureInPicture(_ pictureInPictureController: AVPictureInPictureController) {
        Task { @MainActor in
            self.isActive = true
            self.onStateChanged?(true)
        }
    }

    nonisolated func pictureInPictureControllerDidStartPictureInPicture(_ pictureInPictureController: AVPictureInPictureController) {
        Task { @MainActor in
            self.isActive = true
            self.onStateChanged?(true)
        }
    }

    nonisolated func pictureInPictureController(_ pictureInPictureController: AVPictureInPictureController, failedToStartPictureInPictureWithError error: Error) {
        Task { @MainActor in
            self.isActive = false
            self.onStateChanged?(false)
            self.onError?("开启小窗失败: \(error.localizedDescription)")
        }
    }

    nonisolated func pictureInPictureControllerDidStopPictureInPicture(_ pictureInPictureController: AVPictureInPictureController) {
        Task { @MainActor in
            self.isActive = false
            self.onStateChanged?(false)
        }
    }

    nonisolated func pictureInPictureController(
        _ pictureInPictureController: AVPictureInPictureController,
        restoreUserInterfaceForPictureInPictureStopWithCompletionHandler completionHandler: @escaping (Bool) -> Void
    ) {
        DispatchQueue.main.async { [weak self] in
            self?.isActive = false
            self?.onStateChanged?(false)
            completionHandler(true)
        }
    }

    // MARK: AVPictureInPictureSampleBufferPlaybackDelegate
    nonisolated func pictureInPictureController(_ pictureInPictureController: AVPictureInPictureController, setPlaying playing: Bool) {}

    nonisolated func pictureInPictureControllerTimeRangeForPlayback(_ pictureInPictureController: AVPictureInPictureController) -> CMTimeRange {
        CMTimeRange(start: .zero, duration: .positiveInfinity)
    }

    nonisolated func pictureInPictureControllerIsPlaybackPaused(_ pictureInPictureController: AVPictureInPictureController) -> Bool {
        false
    }

    nonisolated func pictureInPictureController(_ pictureInPictureController: AVPictureInPictureController, didTransitionToRenderSize newRenderSize: CMVideoDimensions) {}

    nonisolated func pictureInPictureController(_ pictureInPictureController: AVPictureInPictureController, skipByInterval skipInterval: CMTime, completion completionHandler: @escaping () -> Void) {
        completionHandler()
    }
}

@MainActor
private final class IOSCursorModelBox {
    let model = IOSCursorPositionModel()
}

private final class IOSTouchScratchState {
    weak var stage: UIView?
    var touchStartTs: CFTimeInterval = 0
    var lastTouchMoveTime: CFTimeInterval = 0
    var touchDownViewPt: CGPoint = .zero
    var touchMaxDispPt: CGFloat = 0
    var touchMovedDist: CGFloat = 0
    var touchMovedPt: CGFloat = 0
    var smoothedPointerVel: CGFloat = 0
    var peakVelocityPtPerSec: CGFloat = 0
    var tapAnchorNorm: CGPoint = CGPoint(x: 0.5, y: 0.5)
    var lastTapEndTs: CFTimeInterval = 0
    var lastTapViewPt: CGPoint = .zero
    var isPotentialDoubleTapDrag = false
    var longPressFired = false
    var dragMouseDownSent = false
    var pencilDown = false
    var orbButtonsDown = Set<UInt32>()
    var orbOwnsClick = false
    var isOneFingerScrolling = false
    var isZoomPanning = false
    var lastTapAtDate: Date = .distantPast
    var oneFingerScrollAccumX: CGFloat = 0
    var oneFingerScrollAccumY: CGFloat = 0
    var lastScrollViewPt: CGPoint = .zero
    var oneFingerScrollAnchored = false
    var physicalKeys = Set<UInt32>()
    var physicalButtons = Set<UInt32>()
    var gcMouseAccumX: Double = 0
    var gcMouseAccumY: Double = 0
    var gcScrollAccumX: Double = 0
    var gcScrollAccumY: Double = 0
    var lastGcMouseInputTs: CFTimeInterval = 0
    var hasSeenGenuineKeyboardKey = false
    var longPressTask: Task<Void, Never>? = nil
}

/// Strictly grace-bounded silent audio keep-alive channel for Stage 1 iOS background grace.
/// Uses `.playback` with `.mixWithOthers` so WeChat voice calls, Apple Music, and system audio are
/// NEVER interrupted; unconditionally stopped & deactivated the instant the grace timer expires.
@MainActor
private final class IOSBackgroundGraceKeepAlive: ObservableObject {
    private var player: AVAudioPlayer? = nil
    private(set) var isActive: Bool = false

    private static let silentWavData: Data = {
        let sampleRate: UInt32 = 8000
        let channels: UInt16 = 1
        let bitsPerSample: UInt16 = 16
        let numSamples: UInt32 = 4000 // 0.5s silence
        let dataSize: UInt32 = numSamples * UInt32(channels) * UInt32(bitsPerSample / 8)
        let byteRate: UInt32 = sampleRate * UInt32(channels) * UInt32(bitsPerSample / 8)
        let blockAlign: UInt16 = channels * (bitsPerSample / 8)
        let chunkSize: UInt32 = 36 + dataSize

        var wav = Data(capacity: Int(44 + dataSize))
        func appendLE<T: FixedWidthInteger>(_ value: T) {
            var le = value.littleEndian
            withUnsafeBytes(of: &le) { wav.append(contentsOf: $0) }
        }
        wav.append(contentsOf: [0x52, 0x49, 0x46, 0x46]) // "RIFF"
        appendLE(chunkSize)
        wav.append(contentsOf: [0x57, 0x41, 0x56, 0x45]) // "WAVE"
        wav.append(contentsOf: [0x66, 0x6D, 0x74, 0x20]) // "fmt "
        appendLE(UInt32(16))
        appendLE(UInt16(1)) // PCM
        appendLE(channels)
        appendLE(sampleRate)
        appendLE(byteRate)
        appendLE(blockAlign)
        appendLE(bitsPerSample)
        wav.append(contentsOf: [0x64, 0x61, 0x74, 0x61]) // "data"
        appendLE(dataSize)
        wav.append(Data(count: Int(dataSize)))
        return wav
    }()

    @discardableResult
    func start(preserveMovieMode: Bool = false) -> Bool {
        if isActive, let existing = player, existing.isPlaying {
            return true
        }
        let session = AVAudioSession.sharedInstance()
        do {
            let targetMode: AVAudioSession.Mode = preserveMovieMode ? .moviePlayback : .default
            if session.category != .playback || session.mode != targetMode {
                try session.setCategory(.playback, mode: targetMode, options: [.mixWithOthers])
            }
            try session.setActive(true)
            let p = try AVAudioPlayer(data: Self.silentWavData)
            p.numberOfLoops = -1
            p.volume = 0.0
            p.prepareToPlay()
            if p.play() {
                player = p
                isActive = true
                return true
            }
        } catch {
            // Best-effort: fallback to UIBackgroundTask window if audio session activation fails.
        }
        player = nil
        isActive = false
        return false
    }

    func stop(deactivateSession: Bool) {
        let wasActive = isActive || player != nil
        player?.stop()
        player = nil
        isActive = false
        if deactivateSession && wasActive {
            try? AVAudioSession.sharedInstance().setActive(false, options: [.notifyOthersOnDeactivation])
        }
    }
}

private struct IOSFrostedCapsulePressStyle: ButtonStyle {
    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .scaleEffect(configuration.isPressed ? 0.97 : 1.0)
            .animation(.easeOut(duration: 0.12), value: configuration.isPressed)
    }
}

/// Complete Modular iOS Compact Standard Remote Desktop Workspace Shell (Zero Liquid Glass).
struct IOSRemoteWorkspaceShell: View {
    @ObservedObject var bridge: QlinkBridge
    let videoController: H264DisplayLayerController
    let hubWsUrl: String
    let targetId: String
    let targetName: String
    var targetOsName: String = ""
    @ObservedObject var store: RemoteSessionStore
    @ObservedObject private var pointerLockManager = QlinkPointerLockManager.shared
    @StateObject private var keymapStore = IOSKeymapStore()
    @State private var cursorBox = IOSCursorModelBox()
    @State private var touchScratch = IOSTouchScratchState()
    @StateObject private var pipManager = IOSLivePiPManager()
    @StateObject private var bgKeepAlive = IOSBackgroundGraceKeepAlive()
    @StateObject private var edgePanDriver = IOSEdgePanDriver()
    private var cursorModel: IOSCursorPositionModel { cursorBox.model }

    let onToggleAudioOutput: (_ enabled: Bool) -> Void
    let onToggleRelayReconnect: (_ forceRelay: Bool) -> Void
    let onForceRelayReconnect: () -> Void
    let onExit: () -> Void

    @Environment(\.scenePhase) private var scenePhase
    @State private var zoomScale: CGFloat = 1.0
    @State private var panOffset: CGPoint = .zero
    @State private var imeKeyboardHeight: CGFloat = 0
    @State private var customKeyboardHeight: CGFloat = 0
    @State private var keyboardPanY: CGFloat = 0
    @State private var keyboardAnchorY: CGFloat?
    @State private var keyboardScreenFrame: CGRect = .null
    @State private var liveAspect: CGFloat = 16.0 / 9.0
    @State private var orientationChosen = false
    @State private var stageSize: CGSize = QlinkOrientationManager.currentWindowBounds().size
    @State private var interfaceOrientation: UIInterfaceOrientation = Self.currentInterfaceOrientation()
    @State private var resetZoomTick: Int = 0
    @State private var zoomPillDimmed: Bool = false
    @State private var zoomPillIdleTick: Int = 0
    @State private var faceIdUnlockWatchdogTask: Task<Void, Never>? = nil
    @State private var unlockPasswordDraft: String = ""
    @State private var hudTelemetryReady: Bool = false
    @State private var hudTelemetryFallbackTask: Task<Void, Never>? = nil
    @State private var middleButtonHeld = false
    @State private var wasBackgrounded = false
    @State private var resumeWatchdogTask: Task<Void, Never>? = nil
    @State private var bgTimeoutTask: Task<Void, Never>? = nil
    @State private var bgTaskId: UIBackgroundTaskIdentifier = .invalid
    @State private var bgEpoch: UInt64 = 0
    @State private var bgEnteredAt: Date? = nil
    @State private var connectHapticPlayed = false
    @State private var firstFrameAutoFallbackTried = false
    @State private var firstFrameStallReason: String? = nil
    @State private var dragButtonHeld = false
    @State private var keymapReleaseToken: Int = 0
    @State private var tapRipple: (id: UInt64, point: CGPoint)? = nil
    @State private var tapRippleSeq: UInt64 = 0
    @State private var longPressHalo: (id: UInt64, point: CGPoint, confirmed: Bool)? = nil
    @State private var longPressHaloProgress: CGFloat = 0
    @State private var longPressHaloSeq: UInt64 = 0
    @State private var longPressHaloShowTask: Task<Void, Never>? = nil
    @State private var showTextFieldInputPill: Bool = false
    @State private var textFieldPillTask: Task<Void, Never>? = nil

    @State private var lastUiInteractionTick: Int = 0
    @State private var assistCodeDraft: String = ""
    @State private var presentedAssistChallenge: AssistChallengeReceipt? = nil
    @State private var lastLocalClipboard: String = ""
    @State private var lastLocalClipboardAt: Date = .distantPast
    @State private var lastPasteboardChangeCount: Int = UIPasteboard.general.changeCount
    @State private var drawerExpanded: Bool = false
    @State private var drawerCanExpand: Bool = true
    @State private var drawerDragging: Bool = false
    @State private var drawerDragOffset: CGFloat = 0
    @State private var drawerDismissing: Bool = false
    @State private var drawerDismissToken: UInt64 = 0
    @State private var showExitConfirm: Bool = false
    @State private var showMicPermissionAlert: Bool = false
    @State private var measuredSafeInsets: EdgeInsets = EdgeInsets()
    @State private var hasMeasuredSafeInsets: Bool = false
    @State private var annStrokeSeq: UInt64 = 1
    @State private var annStrokes: [(points: [CGPoint], createdAt: Date)] = []
    @State private var currentAnnStroke: [CGPoint] = []
    @State private var annSentCount: Int = 0
    @State private var annLastFlushAt: TimeInterval = 0

    private func flushAnnDelta(force: Bool) {
        guard annSentCount < currentAnnStroke.count else { return }
        let now = Date().timeIntervalSinceReferenceDate
        let unsent = currentAnnStroke.count - annSentCount
        if !force && unsent < 10 && (now - annLastFlushAt) < 0.028 { return }
        var flat: [Float] = []
        flat.reserveCapacity(unsent * 2)
        for idx in annSentCount..<currentAnnStroke.count {
            let p = currentAnnStroke[idx]
            flat.append(Float(p.x))
            flat.append(Float(p.y))
        }
        annSentCount = currentAnnStroke.count
        annLastFlushAt = now
        bridge.sendAnnotationStroke(strokeId: annStrokeSeq, pointsXy: flat)
    }

    private func openDrawerSmoothly() {
        drawerDismissToken &+= 1
        drawerDismissing = false
        drawerDragging = false
        drawerDragOffset = 0
        drawerExpanded = false
        withAnimation(.spring(response: 0.34, dampingFraction: 0.86)) {
            store.showKeyboard = false
            store.showDrawer = true
        }
        bumpUiActivity()
    }

    private func dismissDrawerSmoothly() {
        guard store.showDrawer else { return }
        drawerDismissToken &+= 1
        let myToken = drawerDismissToken
        drawerDragging = false
        drawerDismissing = true
        if store.autoHideToolbar == .always && !store.toolbarCollapsed {
            var tx = Transaction()
            tx.disablesAnimations = true
            withTransaction(tx) {
                store.toolbarCollapsed = true
            }
        }
        withAnimation(.spring(response: 0.28, dampingFraction: 0.92)) {
            drawerDragOffset = 0
        }
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.22) {
            guard drawerDismissToken == myToken else { return }
            if store.autoHideToolbar == .always {
                store.toolbarCollapsed = true
            }
            store.showDrawer = false
            drawerExpanded = false
            drawerDismissing = false
        }
        bumpUiActivity()
    }

    private func triggerFullscreenWindow(atX x: Float, y: Float) {
        guard store.fullscreenWindowGuideActive else { return }
        store.fullscreenWindowGuideActive = false
        bridge.toggleWindowFullscreen(atX: x, y: y)
    }

    private func toggleOrientation() {
        orientationChosen = true
        drawerDismissToken &+= 1
        drawerDismissing = false
        drawerDragging = false
        drawerDragOffset = 0
        let nextLand = !QlinkOrientationManager.isCurrentWindowLandscape()
        // Wait for geometry update / bounds change to settle before flipping `store.isLandscape`
        // so the drawer never flashes sideways mid-rotation.
        QlinkOrientationManager.setLandscape(
            nextLand,
            completion: { settledLand in
                if store.isLandscape != settledLand {
                    store.isLandscape = settledLand
                }
                let syncOrientation = {
                    let nextOrient = Self.currentInterfaceOrientation()
                    if nextOrient != .unknown && interfaceOrientation != nextOrient {
                        interfaceOrientation = nextOrient
                    }
                }
                syncOrientation()
                DispatchQueue.main.asyncAfter(deadline: .now() + 0.18) { syncOrientation() }
                DispatchQueue.main.asyncAfter(deadline: .now() + 0.38) { syncOrientation() }
                if !QlinkOrientationManager.isPad {
                    store.preferredSessionLandscape = settledLand
                    store.persist()
                }
            },
            onRejected: {
                if QlinkOrientationManager.isPad {
                    store.showTransientToast("分屏模式下无法自动旋转")
                }
            }
        )
        bumpUiActivity()
    }

    private func triggerTapRipple(at viewPt: CGPoint) {
        tapRippleSeq &+= 1
        let id = tapRippleSeq
        tapRipple = (id: id, point: viewPt)
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.28) {
            if tapRipple?.id == id {
                tapRipple = nil
            }
        }
    }

    private func startLongPressHalo(at viewPt: CGPoint, durationSec: Double = 0.38) {
        longPressHaloShowTask?.cancel()
        longPressHaloSeq &+= 1
        let id = longPressHaloSeq
        let haloPt = CGPoint(x: viewPt.x, y: max(36, viewPt.y - 44))
        longPressHaloShowTask = Task { @MainActor in
            try? await Task.sleep(nanoseconds: 65_000_000)
            guard !Task.isCancelled, longPressHaloSeq == id else { return }
            longPressHaloProgress = 0
            longPressHalo = (id: id, point: haloPt, confirmed: false)
            withAnimation(.linear(duration: max(0.08, durationSec - 0.065))) {
                longPressHaloProgress = 1.0
            }
        }
    }

    private func confirmLongPressHalo(at viewPt: CGPoint) {
        longPressHaloShowTask?.cancel()
        longPressHaloSeq &+= 1
        let id = longPressHaloSeq
        let haloPt = CGPoint(x: viewPt.x, y: max(36, viewPt.y - 44))
        longPressHaloProgress = 1.0
        longPressHalo = (id: id, point: haloPt, confirmed: true)
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.28) {
            if longPressHalo?.id == id {
                withAnimation(.easeOut(duration: 0.14)) {
                    longPressHalo = nil
                    longPressHaloProgress = 0
                }
            }
        }
    }

    private func cancelLongPressHalo() {
        longPressHaloShowTask?.cancel()
        longPressHaloShowTask = nil
        longPressHaloSeq &+= 1
        if longPressHalo != nil {
            longPressHalo = nil
            longPressHaloProgress = 0
        }
    }

    private func maybeShowTextFieldPill() {
        guard !usesTrackpad,
              !store.viewOnly,
              !store.showKeyboard,
              imeKeyboardHeight <= 24,
              !store.showDrawer,
              bridge.cursorShapeId == 1 else {
            return
        }
        textFieldPillTask?.cancel()
        withAnimation(.spring(response: 0.24, dampingFraction: 0.86)) {
            showTextFieldInputPill = true
        }
        textFieldPillTask = Task { @MainActor in
            try? await Task.sleep(nanoseconds: 4_000_000_000)
            guard !Task.isCancelled else { return }
            withAnimation(.easeOut(duration: 0.22)) {
                showTextFieldInputPill = false
            }
        }
    }

    private func bumpUiActivity() {
        lastUiInteractionTick &+= 1
    }

    // On iPad the free area of a keyboard profile is a trackpad. Native tablet
    // contacts and game camera profiles keep their own explicitly selected routing.
    private var usesTrackpad: Bool {
        store.inputMode == .mousePointer ||
            (QlinkOrientationManager.isPad && store.keymapEnabled && !store.tabletTouchMode &&
             !keymapStore.activeProfile.camera3D.enabled && !store.precisionPointerMode)
    }

    private var captureCamera: Bool {
        store.keymapEnabled && keymapStore.activeProfile.camera3D.enabled &&
            !(QlinkOrientationManager.isPad && store.inputMode == .mousePointer)
    }

    private var runtimeProfile: IOSKeymapProfile {
        var profile = keymapStore.activeProfile
        profile.camera3D.enabled = captureCamera
        return profile
    }

    private var mappedMouseControls: Set<UInt32> {
        guard store.keymapEnabled else { return [] }
        return Set(keymapStore.activeProfile.widgets.compactMap { widget -> UInt32? in
            if widget.type == .mouseButton { return widget.mouseButton }
            if widget.type == .scrollWheel { return 0 }
            return nil
        })
    }

    private var hasConnectedHardwareMouse: Bool {
        GCMouse.current != nil || !GCMouse.mice().isEmpty
    }

    private var wantsSystemPointerLock: Bool {
        guard hasConnectedHardwareMouse,
              Self.acceptsPeripheralInput(store, bridge),
              bridge.hasFirstVideoFrame,
              store.externalMouseMode != .disabled else {
            return false
        }
        if store.externalMouseMode == .gameRelativeLocked {
            return true
        }
        // On iPhone, iOS only delivers raw GCMouse deltas while Root Pointer Lock is active;
        // we integrate those deltas into local 120Hz virtual cursor + MouseAbs for 0-drift control.
        return !QlinkOrientationManager.isPad && store.externalMouseMode == .autoDesktopAbsolute
    }

    private var isRelativeLockedMouseActive: Bool {
        hasConnectedHardwareMouse
            && store.externalMouseMode == .gameRelativeLocked
            && pointerLockManager.isSystemLocked
            && Self.acceptsPeripheralInput(store, bridge)
    }

    private var isAbsoluteIndirectPointerActive: Bool {
        !store.viewOnly
            && store.externalMouseMode != .disabled
            && !isRelativeLockedMouseActive
    }

    private var shouldUseLocalVirtualCursor: Bool {
        guard !store.viewOnly, !captureCamera else { return false }
        if store.activePointerSource == .hardwareRelativeLocked && isRelativeLockedMouseActive {
            return false
        }
        return usesTrackpad
            || store.virtualMouseInTouch
            || store.precisionPointerMode
            || store.activePointerSource == .indirectAbsolute
            || store.activePointerSource == .gcMouseVirtualAbsolute
    }

    private func updateExternalMouseRuntimeDetail() {
        guard hasConnectedHardwareMouse else {
            store.externalMouseRuntimeDetail = ""
            return
        }
        switch store.externalMouseMode {
        case .disabled:
            store.externalMouseRuntimeDetail = "已停用外设鼠标直通（仅触控模式）"
        case .gameRelativeLocked:
            if pointerLockManager.isSystemLocked {
                store.externalMouseRuntimeDetail = "游戏指针锁定已激活 · 原始相对位移直通中"
            } else {
                store.externalMouseRuntimeDetail = "等待系统指针锁定（需全屏并轻点远程画面；未锁定时自动按桌面绝对模式兜底）"
            }
        case .autoDesktopAbsolute:
            if QlinkOrientationManager.isPad {
                store.externalMouseRuntimeDetail = "桌面绝对零偏移模式 · 画布内自动隐藏系统灰点"
            } else if pointerLockManager.isSystemLocked {
                store.externalMouseRuntimeDetail = "蓝牙鼠标虚拟光标模式已激活 · 零偏移控制中"
            } else if (CACurrentMediaTime() - touchScratch.lastGcMouseInputTs) < 5.0 {
                store.externalMouseRuntimeDetail = "蓝牙鼠标已激活 · 正在驱动虚拟光标"
            } else {
                store.externalMouseRuntimeDetail = "已配对 · 轻点画面激活直通（或在系统设置开启辅助触控），触屏虚拟光标随时可用"
            }
        }
    }

    private func syncHostCursorVisibility() {
        guard bridge.isConnected else { return }
        bridge.setHostCursorVisible(!shouldUseLocalVirtualCursor)
    }

    private func performExit() {
        let shouldSkipAnimation = !bridge.isConnected
            || !bridge.hasFirstVideoFrame
            || store.backgroundSuspendState != .active
        faceIdUnlockWatchdogTask?.cancel()
        faceIdUnlockWatchdogTask = nil
        hudTelemetryFallbackTask?.cancel()
        hudTelemetryFallbackTask = nil
        bgEpoch &+= 1
        bgTimeoutTask?.cancel()
        bgTimeoutTask = nil
        resumeWatchdogTask?.cancel()
        resumeWatchdogTask = nil
        bgKeepAlive.stop(deactivateSession: true)
        if bgTaskId != .invalid {
            UIApplication.shared.endBackgroundTask(bgTaskId)
            bgTaskId = .invalid
        }
        wasBackgrounded = false
        bgEnteredAt = nil
        RemoteSessionStore.clearLastActiveSession()
        store.backgroundSuspendState = .active
        store.sessionSnapshot = nil
        store.sessionFirstFrameAt = nil
        store.faceIdUnlockPhase = .hidden
        store.faceIdUnlockErrorHint = nil
        store.hostUpdatePromptInfo = nil
        store.hostUpdateCheckDoneForSession = false
        store.dismissRemoteHostUpdate()
        store.cancelSuperResConfirmation()
        store.precisionPointerMode = false
        store.showFloatingHandwriting = false
        QlinkPointerLockManager.setLocked(false)
        if shouldSkipAnimation {
            var tx = Transaction()
            tx.disablesAnimations = true
            withTransaction(tx) {
                store.isExiting = true
                onExit()
            }
        } else {
            onExit()
        }
    }

    private func togglePrecisionPointerMode(at centroidNorm: CGPoint? = nil, fromThreeFingerTap: Bool = false) {
        guard !store.viewOnly, !usesTrackpad, !store.tabletTouchMode else { return }
        releaseHeldDragIfNeeded()
        cancelLongPressHalo()
        store.activePointerSource = .touchVirtual
        store.precisionPointerMode.toggle()
        store.triggerHapticSelection()
        if store.precisionPointerMode {
            if let c = centroidNorm {
                cursorModel.norm = CGPoint(x: min(1, max(0, c.x)), y: min(1, max(0, c.y)))
            }
            if bridge.isConnected {
                bridge.sendMouseAbs(x: Float(cursorModel.norm.x), y: Float(cursorModel.norm.y))
            }
            store.showTransientToast(fromThreeFingerTap ? "已唤出虚拟鼠标" : "已开启精准微调光标")
        } else {
            store.showTransientToast(fromThreeFingerTap ? "已收起虚拟鼠标" : "已返回直触模式")
        }
        syncHostCursorVisibility()
    }

    private func syncLocalClipboardToHostIfNeeded(forceFromForeground: Bool) {
        // Never read UIPasteboard on foreground transitions or unless the user explicitly opted in,
        // preventing unprompted iOS "粘贴自：..." privacy banners.
        guard !forceFromForeground,
              scenePhase == .active,
              bridge.isConnected,
              store.clipboardSyncEnabled,
              !store.viewOnly else {
            return
        }
        let currentCount = UIPasteboard.general.changeCount
        guard currentCount != lastPasteboardChangeCount else {
            return
        }
        lastPasteboardChangeCount = currentCount
        let now = Date()
        if now.timeIntervalSince(lastLocalClipboardAt) < 0.5 {
            return
        }
        if let s = UIPasteboard.general.string, !s.isEmpty {
            let normalized = IOSClipboardHistoryStore.normalize(s)
            if normalized != lastLocalClipboard {
                lastLocalClipboard = normalized
                lastLocalClipboardAt = now
                let capped = normalized.count > 16_384 ? String(normalized.prefix(16_384)) : normalized
                store.clipboardHistory.record(capped)
                bridge.sendClipboard(capped)
            }
        }
    }

    private func syncHostSettingsIfConnected() {
        guard bridge.isConnected else { return }
        store.pushQuality(to: bridge)
        syncHostCursorVisibility()
        if store.hostMuted { store.applyHostMute(true, bridge: bridge) }
        if store.privacyMode != .off { store.applyPrivacy(store.privacyMode, bridge: bridge) }
        if store.lockOnDisconnect { store.applyLockOnDisconnect(true, bridge: bridge) }
        if store.micActive && !store.viewOnly {
            bridge.setMicCaptureEnabled(true)
        } else {
            bridge.setMicCaptureEnabled(false)
        }
    }

    private var isCaptureBlockedByWinlogonService: Bool {
        bridge.isConnected
            && bridge.captureBlockedReason.trimmingCharacters(in: .whitespacesAndNewlines) == "winlogon_requires_service"
    }

    private var isBackgroundGraceDeferred: Bool {
        store.isPipMode
            || pipManager.isActive
            || store.showFileTransferModal
            || store.activeFileTransferCount > 0
            || (bridge.activeFileTransfer?.state == "running")
    }

    private func startBackgroundWarmKeepAlive() {
        let graceSec = RemoteSessionStore.sanitizeBgGraceDuration(store.bgGraceDurationSec)
        let mayAutoStartPip = store.bgAutoPipEnabled && AVPictureInPictureController.isPictureInPictureSupported()
        wasBackgrounded = true
        bgEnteredAt = Date()
        if !mayAutoStartPip {
            bridge.setVideoPaused(true)
        }
        if store.faceIdUnlockPhase == .authenticating {
            faceIdUnlockWatchdogTask?.cancel()
            faceIdUnlockWatchdogTask = nil
            store.faceIdUnlockPhase = .ready
        }
        releaseHeldDragIfNeeded()
        cancelLongPressHalo()
        middleButtonHeld = false
        resumeWatchdogTask?.cancel()
        resumeWatchdogTask = nil
        bgTimeoutTask?.cancel()
        bgEpoch &+= 1
        let token = bgEpoch
        store.backgroundSuspendState = .warmKeepAlive(remainingSec: graceSec)

        // Capture lightweight snapshot & refresh cold-launch LastActiveSession timestamp
        store.sessionSnapshot = IOSSessionResumeSnapshot(
            deviceId: targetId,
            deviceName: targetName,
            isLandscape: store.isLandscape,
            zoomScale: zoomScale,
            inputMode: store.inputMode
        )
        if !store.isAssistSession {
            RemoteSessionStore.saveLastActiveSession(deviceId: targetId, name: targetName)
        }

        if bgTaskId != .invalid {
            UIApplication.shared.endBackgroundTask(bgTaskId)
            bgTaskId = .invalid
        }
        let audioAlive = bgKeepAlive.start(preserveMovieMode: mayAutoStartPip)
        var startedTaskId: UIBackgroundTaskIdentifier = .invalid
        startedTaskId = UIApplication.shared.beginBackgroundTask(withName: "io.qlink.remote.bggrace") {
            let expiringId = startedTaskId
            startedTaskId = .invalid
            if expiringId != .invalid {
                UIApplication.shared.endBackgroundTask(expiringId)
            }
            Task { @MainActor in
                if bgTaskId == expiringId {
                    bgTaskId = .invalid
                }
                guard token == bgEpoch, wasBackgrounded else { return }
                // If the silent keep-alive channel could not start (e.g. system audio restriction),
                // gracefully enter Stage 2 zero-power suspension rather than getting abruptly killed.
                if !bgKeepAlive.isActive && !isBackgroundGraceDeferred {
                    enterZeroPowerSuspendedState()
                }
            }
        }
        bgTaskId = startedTaskId
        _ = audioAlive

        bgTimeoutTask = Task { @MainActor in
            var remaining = graceSec
            var videoPausedInBg = !mayAutoStartPip
            while !Task.isCancelled && token == bgEpoch && wasBackgrounded {
                try? await Task.sleep(nanoseconds: 1_000_000_000)
                guard !Task.isCancelled, token == bgEpoch, wasBackgrounded else { return }
                if !bridge.isConnected {
                    enterZeroPowerSuspendedState()
                    return
                }
                if isBackgroundGraceDeferred {
                    // Pause countdown while file transfer or PiP is active; restore video if PiP took over.
                    if store.isPipMode || pipManager.isActive {
                        videoPausedInBg = false
                        bridge.setVideoPaused(false)
                    }
                    continue
                }
                if !videoPausedInBg {
                    videoPausedInBg = true
                    bridge.setVideoPaused(true)
                }
                remaining -= 1
                store.backgroundSuspendState = .warmKeepAlive(remainingSec: max(0, remaining))
                if remaining <= 0 {
                    break
                }
            }
            guard !Task.isCancelled, token == bgEpoch, wasBackgrounded else { return }
            enterZeroPowerSuspendedState()
        }
    }

    /// Stage 2: Grace period elapsed — 100% release audio keep-alive & BackgroundTask, gracefully
    /// disconnect to release Host occupancy (zero battery), and remain in the session container
    /// without kicking the user back to Home.
    private func enterZeroPowerSuspendedState() {
        bgEpoch &+= 1
        bgTimeoutTask?.cancel()
        bgTimeoutTask = nil
        resumeWatchdogTask?.cancel()
        resumeWatchdogTask = nil
        wasBackgrounded = false
        bgEnteredAt = nil
        bgKeepAlive.stop(deactivateSession: true)
        if bgTaskId != .invalid {
            UIApplication.shared.endBackgroundTask(bgTaskId)
            bgTaskId = .invalid
        }
        store.micActive = false
        bridge.setMicCaptureEnabled(false, deactivateOnStop: true)
        store.showDrawer = false
        store.showKeyboard = false
        store.faceIdUnlockPhase = .hidden
        store.faceIdUnlockErrorHint = nil
        faceIdUnlockWatchdogTask?.cancel()
        faceIdUnlockWatchdogTask = nil
        bridge.disconnect()
        store.backgroundSuspendState = .zeroPowerSuspended
    }

    /// Stage 3: Seamless foreground auto-resume from zero-power suspension.
    private func resumeFromBackgroundSuspension() {
        guard !store.isExiting else { return }
        bgEpoch &+= 1
        bgTimeoutTask?.cancel()
        bgTimeoutTask = nil
        let shouldDeactivate = (wasBackgrounded || bgKeepAlive.isActive)
            && (!bridge.isConnected || (!store.soundEnabled && !store.isPipMode && !pipManager.isActive && !store.micActive))
        bgKeepAlive.stop(deactivateSession: shouldDeactivate)
        if bgTaskId != .invalid {
            UIApplication.shared.endBackgroundTask(bgTaskId)
            bgTaskId = .invalid
        }
        wasBackgrounded = false
        bgEnteredAt = nil
        firstFrameStallReason = nil
        withAnimation(.easeOut(duration: 0.18)) {
            store.backgroundSuspendState = .autoResuming
        }
        videoController.recreateDisplayLayer()
        bridge.setVideoPaused(false)
        onToggleRelayReconnect(store.forceRelayBoost)
        resumeWatchdogTask?.cancel()
        resumeWatchdogTask = Task { @MainActor in
            let started = ProcessInfo.processInfo.systemUptime
            while !Task.isCancelled, store.backgroundSuspendState == .autoResuming {
                try? await Task.sleep(nanoseconds: 1_000_000_000)
                guard !Task.isCancelled, store.backgroundSuspendState == .autoResuming else { return }
                if bridge.isConnected && bridge.hasFirstVideoFrame { return }
                let elapsed = ProcessInfo.processInfo.systemUptime - started
                if elapsed < 12 || (bridge.connectionAttemptActive && elapsed < 120) { continue }
                withAnimation(.easeOut(duration: 0.2)) {
                    enterZeroPowerSuspendedState()
                }
                store.showTransientToast("恢复连接超时，请点击「立即恢复连接」重试", duration: 3.5)
                return
            }
        }
    }

    // MARK: - UU-Style Frosted Liquid Glass Face ID Unlock FSM (5 Iron Laws)

    private var canShowFaceIdUnlockCapsule: Bool {
        let imeActive = imeKeyboardHeight > 24
        return bridge.isConnected
            && (bridge.hasFirstVideoFrame || bridge.hostSessionLocked)
            && bridge.hostSessionLocked
            && !bridge.authChallengeRequired
            && !store.viewOnly
            && !store.showDrawer
            && !store.showKeyboard
            && !imeActive
            && !store.hostUpdateActive
            && store.hostUpdatePromptInfo == nil
            && !store.showGuideOverlay
            && !isCaptureBlockedByWinlogonService
            && store.backgroundSuspendState == .active
    }

    private var effectiveFaceIdUnlockPhase: IOSFaceIdUnlockPhase {
        guard bridge.isConnected,
              (bridge.hostSessionLocked || isCaptureBlockedByWinlogonService),
              !store.viewOnly,
              !store.showDrawer,
              !store.hostUpdateActive,
              store.backgroundSuspendState == .active else {
            return .hidden
        }
        switch store.faceIdUnlockPhase {
        case .serviceGuide, .savePassword, .authenticating, .unlocking:
            return store.faceIdUnlockPhase
        case .hidden, .ready:
            return canShowFaceIdUnlockCapsule ? .ready : .hidden
        }
    }

    private func handleFaceIdCapsuleTap() {
        guard bridge.isConnected,
              (bridge.hostSessionLocked || isCaptureBlockedByWinlogonService),
              !bridge.authChallengeRequired,
              !store.viewOnly else {
            return
        }
        // Single-Flight Lock: never re-enter while authenticating or unlocking.
        guard store.faceIdUnlockPhase != .authenticating && store.faceIdUnlockPhase != .unlocking else {
            return
        }
        store.triggerHapticClick()
        store.faceIdUnlockErrorHint = nil

        // Iron Law 2: Pre-check SYSTEM service privilege BEFORE invoking Face ID.
        if !bridge.hostRunningAsSystem {
            withAnimation(.spring(response: 0.28, dampingFraction: 0.86)) {
                store.showDrawer = false
                drawerExpanded = false
                store.faceIdUnlockPhase = .serviceGuide
            }
            return
        }

        // Iron Law 3: No saved password -> inline frosted password card that chains directly into unlock.
        if store.autoUnlockPassword.isEmpty {
            unlockPasswordDraft = ""
            withAnimation(.spring(response: 0.28, dampingFraction: 0.86)) {
                store.showDrawer = false
                drawerExpanded = false
                store.faceIdUnlockPhase = .savePassword
            }
            return
        }

        startFaceIdAuthenticationAndUnlock()
    }

    private func startFaceIdAuthenticationAndUnlock(allowWhenUnlocked: Bool = false) {
        guard bridge.isConnected,
              (allowWhenUnlocked || bridge.hostSessionLocked),
              !bridge.authChallengeRequired,
              !store.viewOnly,
              !store.autoUnlockPassword.isEmpty else {
            return
        }
        guard store.faceIdUnlockPhase != .authenticating && store.faceIdUnlockPhase != .unlocking else {
            return
        }
        if !bridge.hostRunningAsSystem {
            if bridge.hostSessionLocked {
                withAnimation(.spring(response: 0.28, dampingFraction: 0.86)) {
                    store.faceIdUnlockPhase = .serviceGuide
                }
            } else {
                store.showTransientToast("被控端未以系统服务运行，无法操作 Windows 锁屏界面", duration: 4.5)
            }
            return
        }
        store.faceIdUnlockErrorHint = nil
        withAnimation(.easeOut(duration: 0.16)) {
            store.faceIdUnlockPhase = .authenticating
        }
        faceIdUnlockWatchdogTask?.cancel()
        faceIdUnlockWatchdogTask = Task { @MainActor in
            try? await Task.sleep(nanoseconds: 25_000_000_000)
            guard !Task.isCancelled, store.faceIdUnlockPhase == .authenticating else { return }
            withAnimation(.easeOut(duration: 0.2)) {
                store.faceIdUnlockPhase = bridge.hostSessionLocked ? .ready : .hidden
            }
        }
        authenticateWithDeviceOwner(reason: "验证身份以解锁远程电脑") { ok, _ in
            guard store.faceIdUnlockPhase == .authenticating else { return }
            faceIdUnlockWatchdogTask?.cancel()
            faceIdUnlockWatchdogTask = nil
            if !ok {
                withAnimation(.easeOut(duration: 0.18)) {
                    store.faceIdUnlockPhase = bridge.hostSessionLocked ? .ready : .hidden
                }
                store.showTransientToast("已取消身份验证", duration: 1.8)
                return
            }
            guard bridge.isConnected, !store.viewOnly else {
                store.faceIdUnlockPhase = .hidden
                return
            }
            if !bridge.hostSessionLocked {
                if allowWhenUnlocked {
                    store.faceIdUnlockPhase = .hidden
                    store.triggerAutoUnlockNow(using: bridge)
                    store.showTransientToast("验证通过，已发送解锁指令")
                } else {
                    store.triggerHapticSuccess()
                    withAnimation(.easeOut(duration: 0.18)) {
                        store.faceIdUnlockPhase = .hidden
                        store.faceIdUnlockErrorHint = nil
                    }
                }
                return
            }
            withAnimation(.easeOut(duration: 0.16)) {
                store.faceIdUnlockPhase = .unlocking
            }
            store.triggerAutoUnlockNow(using: bridge)
            faceIdUnlockWatchdogTask?.cancel()
            faceIdUnlockWatchdogTask = Task { @MainActor in
                try? await Task.sleep(nanoseconds: 8_000_000_000)
                guard !Task.isCancelled, store.faceIdUnlockPhase == .unlocking else { return }
                if !bridge.hostSessionLocked {
                    store.triggerHapticSuccess()
                    withAnimation(.easeOut(duration: 0.2)) {
                        store.faceIdUnlockPhase = .hidden
                        store.faceIdUnlockErrorHint = nil
                    }
                } else {
                    withAnimation(.easeOut(duration: 0.2)) {
                        store.faceIdUnlockPhase = .ready
                        store.faceIdUnlockErrorHint = "解锁超时，请核对 Windows 密码 / PIN 是否正确"
                    }
                }
            }
        }
    }

    private func handleAutoUnlockFeedback(_ feedback: (id: UUID, ok: Bool, reason: String)?) {
        guard let feedback, store.faceIdUnlockPhase == .unlocking else { return }
        store.lastConsumedUnlockFeedbackAt = Date()
        if feedback.ok {
            if !bridge.hostSessionLocked {
                faceIdUnlockWatchdogTask?.cancel()
                faceIdUnlockWatchdogTask = nil
                store.triggerHapticSuccess()
                withAnimation(.easeOut(duration: 0.2)) {
                    store.faceIdUnlockPhase = .hidden
                    store.faceIdUnlockErrorHint = nil
                }
            }
            return
        }
        faceIdUnlockWatchdogTask?.cancel()
        faceIdUnlockWatchdogTask = nil
        let reason = feedback.reason.trimmingCharacters(in: .whitespacesAndNewlines)
        if reason.contains("SECURE_DESKTOP_PRIVILEGE_REQUIRED") {
            withAnimation(.spring(response: 0.28, dampingFraction: 0.86)) {
                store.faceIdUnlockErrorHint = nil
                store.faceIdUnlockPhase = .serviceGuide
            }
        } else if reason.contains("UNLOCK_STILL_LOCKED") {
            withAnimation(.easeOut(duration: 0.2)) {
                store.faceIdUnlockPhase = .ready
                store.faceIdUnlockErrorHint = "密码或 PIN 不正确，电脑仍处于锁屏状态"
            }
        } else if reason.contains("UNLOCK_DESKTOP_ATTACH_FAILED") || reason.contains("UNLOCK_OPEN_DESKTOP_FAILED") {
            withAnimation(.easeOut(duration: 0.2)) {
                store.faceIdUnlockPhase = .ready
                store.faceIdUnlockErrorHint = "无法接入锁屏安全桌面，请检查系统服务或手动解锁"
            }
        } else {
            withAnimation(.easeOut(duration: 0.2)) {
                store.faceIdUnlockPhase = .ready
                store.faceIdUnlockErrorHint = reason.isEmpty ? "解锁未通过，请核对锁屏密码" : "解锁失败：\(reason)"
            }
        }
    }

    private func followKeyboardTarget() {
        keyboardAnchorY = cursorModel.norm.y
        updateKeyboardViewportPan()
    }

    // Convert the keyboard from its screen to the full window & stage, supporting
    // docked, Split View, Stage Manager, iPad floating/shortcut bars, and WeType's
    // two-stage candidate toolbar expansion (`keyboardWillChangeFrame` + `keyboardDidChangeFrame`).
    private func updateKeyboardViewportPan() {
        let bh = stageSize.height
        let bw = stageSize.width
        guard bh > 1, bw > 1 else { return }
        var dock: CGFloat = 0
        let activeWindow = touchScratch.stage?.window ?? QlinkOrientationManager.activeScene?.keyWindow
        if !keyboardScreenFrame.isNull, let win = activeWindow {
            let winFrame = win.convert(keyboardScreenFrame, from: win.screen.coordinateSpace)
            let winOverlap = winFrame.intersection(win.bounds)
            // Require bottom-docked anchor (`maxY` near window bottom) so an iPad Floating
            // Keyboard dragged mid-screen never shoves the IME toolbar off the top edge, while
            // still tracking WeType candidate bars and narrow bottom shortcut bars.
            if !winOverlap.isNull && winOverlap.height > 20 && winOverlap.maxY >= win.bounds.maxY - 12 && winOverlap.minY < win.bounds.maxY - 1 {
                dock = max(0, win.bounds.maxY - winOverlap.minY)
            }
        }
        if abs(imeKeyboardHeight - dock) > 0.5 { imeKeyboardHeight = dock }
        let panelPad: CGFloat = dock > 0 ? 8 : max(6, Self.currentWindowSafeInsets().bottom)
        let panel = store.showKeyboard ? customKeyboardHeight + panelPad : 0
        let covered = keyboardStageCoverage(dock: dock, panel: panel, stageHeight: bh)
        let height = IOSRemoteViewportGeometry(size: stageSize, aspect: liveAspect, zoom: zoomScale).fittedRect.height * zoomScale
        let center = bh * 0.5 + panOffset.y
        let visible = bh - covered
        // When Windows Lock Screen is active, ensure the centered PIN/password field (around y=0.62)
        // is lifted cleanly into the vertical center of the unobstructed area above the keyboard.
        let effectiveAnchorNormY: CGFloat = bridge.hostSessionLocked
            ? max(0.62, keyboardAnchorY ?? 0.62)
            : (keyboardAnchorY ?? cursorModel.norm.y)
        let anchor = center + (effectiveAnchorNormY - 0.5) * height
        // Expose the insertion point with comfortable clearance above keyboard/IME bar.
        // In portrait (empty letterbox above video) or zoomed-in state, allow lifting into
        // available top headroom + modest bottom clearance so bottom input boxes stay visible.
        let margin: CGFloat = zoomScale > 1.05 ? 68 : 54
        let bottomSlack = max(0, center + height * 0.5 - visible)
        let topRoom = max(0, center - height * 0.5 - 12)
        let extraClearance: CGFloat = zoomScale > 1.05 ? min(margin, 48) : 0
        let lockScreenLiftCap: CGFloat = bridge.hostSessionLocked ? max(0, anchor - visible * 0.44) : 0
        let maxLift = max(bottomSlack + extraClearance, max(min(max(0, bh - covered - 48), topRoom), lockScreenLiftCap))
        let targetY: CGFloat = bridge.hostSessionLocked ? max(28, visible * 0.48) : max(24, visible - margin)
        let needed = max(0, anchor - targetY)
        let shift = covered > 16 ? -min(maxLift, needed) : 0
        if shift == 0 || abs(shift - keyboardPanY) > 0.5 { keyboardPanY = shift }
    }

    // The view may start above a letterbox/notch and end above a reserved toolbar. The
    // keyboard dock is in window coordinates; only its overlap with video stage is relevant.
    private func keyboardStageCoverage(dock: CGFloat, panel: CGFloat, stageHeight: CGFloat) -> CGFloat {
        guard let stage = touchScratch.stage, let win = stage.window, dock + panel > 0 else {
            return min(stageHeight, dock + panel)
        }
        let stageFrame = stage.convert(stage.bounds, to: win)
        let occlusionTop = win.bounds.maxY - dock - panel
        return min(stageHeight, max(0, stageFrame.maxY - occlusionTop))
    }

    // A manual pan or a zoom around the center can reduce the available space even
    // when the keyboard frame is unchanged. Do not pull the viewport back to the cursor.
    private func clampKeyboardShift() {
        guard keyboardPanY < 0 else { return }
        let bh = stageSize.height
        let height = IOSRemoteViewportGeometry(size: stageSize, aspect: liveAspect, zoom: zoomScale).fittedRect.height * zoomScale
        let panelPad: CGFloat = imeKeyboardHeight > 0 ? 8 : max(6, Self.currentWindowSafeInsets().bottom)
        let panel = store.showKeyboard ? customKeyboardHeight + panelPad : 0
        let covered = keyboardStageCoverage(dock: imeKeyboardHeight, panel: panel, stageHeight: bh)
        let center = bh * 0.5 + panOffset.y
        let visible = bh - covered
        let bottomSlack = max(0, center + height * 0.5 - visible)
        let topRoom = max(0, center - height * 0.5 - 12)
        let extraClearance: CGFloat = zoomScale > 1.05 ? 48 : 0
        let maxLift = max(bottomSlack + extraClearance, min(max(0, bh - covered - 48), topRoom))
        if -keyboardPanY > max(0, maxLift) { keyboardPanY = -max(0, maxLift) }
    }

    /// Smooth frame-rate-independent damped linear edge-panning when zoomed in (`zoomScale > 1.01`).
    private func autoPanViewportForCursor(_ norm: CGPoint, pointerDown: Bool = true) {
        guard zoomScale > 1.01 else {
            edgePanDriver.stop(reset: true)
            return
        }
        edgePanDriver.updatePointer(
            norm: norm,
            pointerDown: pointerDown,
            stageSize: stageSize,
            videoAspect: liveAspect,
            zoomScale: zoomScale,
            keyboardPanY: keyboardPanY,
            currentPanOffset: panOffset
        ) { nextPan, deltaPan in
            if hypot(nextPan.x - panOffset.x, nextPan.y - panOffset.y) > 0.2 {
                panOffset = nextPan
                // While dragging with a stationary finger at the screen edge during zoom,
                // advance `cursorModel.norm` in lockstep with the revealed desktop viewport!
                if dragButtonHeld || touchScratch.dragMouseDownSent || !touchScratch.orbButtonsDown.isEmpty {
                    let fitted = IOSRemoteViewportGeometry(size: stageSize, aspect: liveAspect).fittedRect
                    let vidW = max(1, fitted.width)
                    let vidH = max(1, fitted.height)
                    let shifted = CGPoint(
                        x: min(1.0, max(0.0, cursorModel.norm.x - deltaPan.x / (vidW * zoomScale))),
                        y: min(1.0, max(0.0, cursorModel.norm.y - deltaPan.y / (vidH * zoomScale)))
                    )
                    cursorModel.norm = shifted
                    bridge.sendMouseAbs(x: Float(shifted.x), y: Float(shifted.y))
                }
            }
        }
    }

    private func ensurePipCallbacks() {
        pipManager.onStateChanged = { active in
            store.isPipMode = active
            videoController.allowBackgroundDecode = active
            if active {
                bgKeepAlive.stop(deactivateSession: false)
                bridge.setVideoPaused(false)
                bridge.requestIdr()
            } else if scenePhase == .background && bridge.isConnected && !store.isExiting {
                if !wasBackgrounded {
                    startBackgroundWarmKeepAlive()
                } else if case .warmKeepAlive(let remainingSec) = store.backgroundSuspendState, remainingSec > 0 {
                    bridge.setVideoPaused(true)
                    if bgTimeoutTask == nil {
                        startBackgroundWarmKeepAlive()
                    } else {
                        _ = bgKeepAlive.start(preserveMovieMode: false)
                    }
                } else {
                    enterZeroPowerSuspendedState()
                }
            }
        }
        pipManager.onError = { msg in
            store.showTransientToast(msg)
        }
    }

    private func startPiP() {
        ensurePipCallbacks()
        videoController.allowBackgroundDecode = true
        pipManager.start(displayLayer: videoController.displayLayer)
    }

    private func stopPiP() {
        pipManager.stop()
        videoController.allowBackgroundDecode = false
        videoController.recreateDisplayLayer()
        bridge.requestIdr()
    }

    private func interruptRemoteInput() {
        (touchScratch.stage as? H264DisplayLayerView.TouchDisplayView)?.interruptInput()
        edgePanDriver.stop(reset: false)
        releaseHeldDragIfNeeded()
        cancelLongPressHalo()
        for button in Array(touchScratch.orbButtonsDown) { handleOrbButton(button, false) }
        keymapReleaseToken &+= 1
        releasePhysicalInputs()
    }

    private func releaseHeldDragIfNeeded() {
        if touchScratch.pencilDown {
            touchScratch.pencilDown = false
            bridge.sendMouseButton(1, pressed: false)
        }
        touchScratch.longPressTask?.cancel()
        touchScratch.longPressTask = nil
        touchScratch.lastTapEndTs = 0
        if dragButtonHeld {
            dragButtonHeld = false
        }
        if touchScratch.dragMouseDownSent {
            touchScratch.dragMouseDownSent = false
            bridge.sendMouseButtonAt(x: Float(cursorModel.norm.x), y: Float(cursorModel.norm.y), button: 1, pressed: false)
        }
    }

    private func releasePhysicalInputs() {
        for vk in touchScratch.physicalKeys { bridge.sendKey(vk: vk, pressed: false) }
        for button in touchScratch.physicalButtons { bridge.sendMouseButton(button, pressed: false) }
        touchScratch.physicalKeys.removeAll()
        touchScratch.physicalButtons.removeAll()
    }

    @MainActor
    private static func acceptsPeripheralInput(_ store: RemoteSessionStore, _ bridge: QlinkBridge) -> Bool {
        UIApplication.shared.applicationState == .active && bridge.isConnected &&
            !bridge.authChallengeRequired && !store.viewOnly && !store.showKeyboard &&
            !store.showFloatingHandwriting &&
            !store.showDrawer && !store.showKeymapEditor && !store.showGuideOverlay &&
            !store.showTerminalModal && !store.showFileTransferModal &&
            !store.showPortForwardModal && !store.isPipMode && !store.isExiting
    }

    private func teardownKeyboardHandlers() {
        GCKeyboard.coalesced?.keyboardInput?.keyChangedHandler = nil
    }

    private func teardownMouseHandlers() {
        var seen = Set<ObjectIdentifier>()
        var mice = GCMouse.mice()
        if let cur = GCMouse.current { mice.append(cur) }
        for m in mice where seen.insert(ObjectIdentifier(m)).inserted {
            guard let mouse = m.mouseInput else { continue }
            mouse.mouseMovedHandler = nil
            mouse.scroll.valueChangedHandler = nil
            mouse.leftButton.pressedChangedHandler = nil
            mouse.rightButton?.pressedChangedHandler = nil
            mouse.middleButton?.pressedChangedHandler = nil
            for aux in mouse.auxiliaryButtons ?? [] {
                aux.pressedChangedHandler = nil
            }
        }
        touchScratch.gcMouseAccumX = 0
        touchScratch.gcMouseAccumY = 0
        touchScratch.gcScrollAccumX = 0
        touchScratch.gcScrollAccumY = 0
    }

    private func teardownHardwarePeripherals() {
        for gc in GCController.controllers().prefix(4) {
            gc.extendedGamepad?.valueChangedHandler = nil
        }
        teardownKeyboardHandlers()
        teardownMouseHandlers()
    }

    private static func isLikelyCompositeMouseKeyboard(kbVendor: String?, mouseVendor: String?, hasMouse: Bool) -> Bool {
        guard hasMouse else { return false }
        let kv = (kbVendor ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
        let mv = (mouseVendor ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
        if !kv.isEmpty && !mv.isEmpty && kv.caseInsensitiveCompare(mv) == .orderedSame {
            return true
        }
        let lower = kv.lowercased()
        if lower.contains("mouse") || lower.contains("nearlink") || lower.contains("trackpad") || lower.contains("鼠标") {
            return true
        }
        if kv.isEmpty && !mv.isEmpty {
            let mLower = mv.lowercased()
            if mLower.contains("mouse") || mLower.contains("nearlink") || mLower.contains("atk")
                || mLower.contains("logi") || mLower.contains("razer") || mLower.contains("g pro")
                || mLower.contains("viper") || mLower.contains("deathadder") {
                return true
            }
        }
        return false
    }

    private func setupHardwarePeripherals() {
        let controllers = GCController.controllers()
        store.connectedGamepadCount = controllers.count

        let primaryMouse = GCMouse.current ?? GCMouse.mice().first
        let mouseVendor = primaryMouse?.vendorName?.trimmingCharacters(in: .whitespacesAndNewlines)
        let resolvedMouseName: String = {
            guard primaryMouse != nil else { return "无" }
            if let v = mouseVendor, !v.isEmpty { return v }
            return "外接蓝牙鼠标"
        }()
        store.connectedMouseName = resolvedMouseName

        if let kbObj = GCKeyboard.coalesced {
            let kbVendor = kbObj.vendorName?.trimmingCharacters(in: .whitespacesAndNewlines)
            let isComposite = !touchScratch.hasSeenGenuineKeyboardKey &&
                Self.isLikelyCompositeMouseKeyboard(
                    kbVendor: kbVendor,
                    mouseVendor: mouseVendor,
                    hasMouse: primaryMouse != nil
                )
            store.externalKeyboardIsCompositeMouse = isComposite
            if isComposite {
                store.connectedKeyboardName = "无"
            } else if let v = kbVendor, !v.isEmpty {
                store.connectedKeyboardName = v
            } else {
                store.connectedKeyboardName = "外接实体键盘"
            }
        } else {
            touchScratch.hasSeenGenuineKeyboardKey = false
            store.externalKeyboardIsCompositeMouse = false
            store.connectedKeyboardName = "无"
        }

        if primaryMouse == nil && store.activePointerSource != .touchVirtual {
            store.activePointerSource = .touchVirtual
        }
        updateExternalMouseRuntimeDetail()
        QlinkPointerLockManager.setLocked(wantsSystemPointerLock)

        for (idx, gc) in controllers.prefix(4).enumerated() {
            guard let gp = gc.extendedGamepad else { continue }
            let slot = UInt32(idx)
            gp.valueChangedHandler = { [weak bridge, weak store] pad, _ in
                guard let bridge, let store, !store.viewOnly else { return }
                var btns: UInt32 = 0
                if pad.dpad.up.isPressed { btns |= 0x0001 }
                if pad.dpad.down.isPressed { btns |= 0x0002 }
                if pad.dpad.left.isPressed { btns |= 0x0004 }
                if pad.dpad.right.isPressed { btns |= 0x0008 }
                if pad.buttonMenu.isPressed { btns |= 0x0010 }
                if pad.buttonOptions?.isPressed == true { btns |= 0x0020 }
                if pad.leftThumbstickButton?.isPressed == true { btns |= 0x0040 }
                if pad.rightThumbstickButton?.isPressed == true { btns |= 0x0080 }
                if pad.leftShoulder.isPressed { btns |= 0x0100 }
                if pad.rightShoulder.isPressed { btns |= 0x0200 }
                if pad.buttonA.isPressed { btns |= 0x1000 }
                if pad.buttonB.isPressed { btns |= 0x2000 }
                if pad.buttonX.isPressed { btns |= 0x4000 }
                if pad.buttonY.isPressed { btns |= 0x8000 }
                let lt = UInt32(pad.leftTrigger.value * 255.0)
                let rt = UInt32(pad.rightTrigger.value * 255.0)
                let lx = Int32(pad.leftThumbstick.xAxis.value * 32767.0)
                let ly = Int32(pad.leftThumbstick.yAxis.value * 32767.0)
                let rx = Int32(pad.rightThumbstick.xAxis.value * 32767.0)
                let ry = Int32(pad.rightThumbstick.yAxis.value * 32767.0)
                Task { @MainActor in
                    bridge.sendGamepad(slot: slot, buttons: btns, leftTrigger: lt, rightTrigger: rt, leftX: lx, leftY: ly, rightX: rx, rightY: ry)
                }
            }
        }

        if let kb = GCKeyboard.coalesced?.keyboardInput {
            kb.keyChangedHandler = { [weak bridge, weak store, weak scratch = touchScratch] _, _, keyCode, pressed in
                Task { @MainActor in
                    guard let bridge, let store, let scratch,
                          let vk = Self.hidUsageToWinVk(keyCode.rawValue) else { return }
                    if pressed {
                        guard store.externalKeyboardEnabled else { return }
                        if store.externalKeyboardIsCompositeMouse {
                            scratch.hasSeenGenuineKeyboardKey = true
                            store.externalKeyboardIsCompositeMouse = false
                            let v = GCKeyboard.coalesced?.vendorName?.trimmingCharacters(in: .whitespacesAndNewlines)
                            store.connectedKeyboardName = (v?.isEmpty == false) ? v! : "外接实体键盘"
                        }
                        guard Self.acceptsPeripheralInput(store, bridge), scratch.physicalKeys.insert(vk).inserted else { return }
                    } else if scratch.physicalKeys.remove(vk) == nil { return }
                    bridge.sendKey(vk: vk, pressed: pressed)
                }
            }
        }

        var seenMice = Set<ObjectIdentifier>()
        var allMice = GCMouse.mice()
        if let cur = GCMouse.current { allMice.append(cur) }
        for mouseObj in allMice where seenMice.insert(ObjectIdentifier(mouseObj)).inserted {
            guard let mouse = mouseObj.mouseInput else { continue }
            mouse.mouseMovedHandler = { [weak bridge, weak store, weak scratch = touchScratch, weak cursor = cursorModel] _, dx, dy in
                Task { @MainActor in
                    guard let bridge, let store, let scratch, let cursor,
                          store.externalMouseMode != .disabled,
                          Self.acceptsPeripheralInput(store, bridge) else { return }
                    let isLocked = QlinkPointerLockManager.shared.isSystemLocked
                    let speed = max(0.3, min(3.0, store.pointerSpeed))

                    // Path A: True Pointer Lock + Game Relative Mode -> zero-drift raw relative passthrough.
                    if store.externalMouseMode == .gameRelativeLocked && isLocked {
                        scratch.lastGcMouseInputTs = CACurrentMediaTime()
                        if store.activePointerSource != .hardwareRelativeLocked {
                            store.activePointerSource = .hardwareRelativeLocked
                            bridge.setHostCursorVisible(true)
                        }
                        scratch.gcMouseAccumX += Double(dx) * speed * 1.2
                        scratch.gcMouseAccumY += Double(-dy) * speed * 1.2
                        let ix = Int32(scratch.gcMouseAccumX.rounded(.towardZero))
                        let iy = Int32(scratch.gcMouseAccumY.rounded(.towardZero))
                        if ix != 0 || iy != 0 {
                            scratch.gcMouseAccumX -= Double(ix)
                            scratch.gcMouseAccumY -= Double(iy)
                            bridge.sendMouseRel(dx: ix, dy: iy)
                        }
                        return
                    }

                    // Path B: iPhone Desktop Absolute Mode -> integrate GCMouse deltas into local 120Hz
                    // virtual cursor + MouseAbs only while OS Pointer Lock is active (mutually exclusive
                    // with AssistiveTouch indirectPointer events to prevent double-firing).
                    if !QlinkOrientationManager.isPad && store.externalMouseMode == .autoDesktopAbsolute && isLocked {
                        scratch.lastGcMouseInputTs = CACurrentMediaTime()
                        if store.activePointerSource != .gcMouseVirtualAbsolute {
                            store.activePointerSource = .gcMouseVirtualAbsolute
                            bridge.setHostCursorVisible(false)
                        }
                        let normGain = 0.00115 * speed
                        let next = CGPoint(
                            x: min(1.0, max(0.0, cursor.norm.x + CGFloat(Double(dx) * normGain))),
                            y: min(1.0, max(0.0, cursor.norm.y + CGFloat(Double(-dy) * normGain)))
                        )
                        cursor.norm = next
                        bridge.sendMouseAbs(x: Float(next.x), y: Float(next.y))
                    }
                }
            }
            mouse.scroll.valueChangedHandler = { [weak bridge, weak store, weak scratch = touchScratch] _, dx, dy in
                Task { @MainActor in
                    guard let bridge, let store, let scratch,
                          store.externalMouseMode != .disabled,
                          Self.acceptsPeripheralInput(store, bridge) else { return }
                    let isLocked = QlinkPointerLockManager.shared.isSystemLocked
                    let gcOwnsPrimary = isLocked && (
                        store.externalMouseMode == .gameRelativeLocked
                            || (!QlinkOrientationManager.isPad && store.externalMouseMode == .autoDesktopAbsolute)
                    )
                    guard gcOwnsPrimary else { return }
                    scratch.lastGcMouseInputTs = CACurrentMediaTime()
                    scratch.gcScrollAccumX += Double(dx) * 120.0
                    scratch.gcScrollAccumY += Double(dy) * 120.0
                    let wx = Int32(scratch.gcScrollAccumX.rounded(.towardZero))
                    let wy = Int32(scratch.gcScrollAccumY.rounded(.towardZero))
                    if wx != 0 || wy != 0 {
                        scratch.gcScrollAccumX -= Double(wx)
                        scratch.gcScrollAccumY -= Double(wy)
                        bridge.sendMouseWheel(dx: wx, dy: wy)
                    }
                }
            }
            var buttons: [(UInt32, GCControllerButtonInput?, Bool)] = [
                (1, mouse.leftButton, false),
                (2, mouse.rightButton, false),
                (3, mouse.middleButton, true),
            ]
            if let aux = mouse.auxiliaryButtons {
                if aux.count > 0 { buttons.append((4, aux[0], true)) }
                if aux.count > 1 { buttons.append((5, aux[1], true)) }
            }
            for (code, input, alwaysPassthrough) in buttons {
                input?.pressedChangedHandler = { [weak bridge, weak store, weak scratch = touchScratch, weak cursor = cursorModel] _, _, pressed in
                    Task { @MainActor in
                        guard let bridge, let store, let scratch, let cursor,
                              store.externalMouseMode != .disabled else { return }
                        let isLocked = QlinkPointerLockManager.shared.isSystemLocked
                        let gcOwnsPrimary = isLocked && (
                            store.externalMouseMode == .gameRelativeLocked
                                || (!QlinkOrientationManager.isPad && store.externalMouseMode == .autoDesktopAbsolute)
                        )
                        if pressed {
                            guard gcOwnsPrimary || alwaysPassthrough else { return }
                            guard Self.acceptsPeripheralInput(store, bridge),
                                  scratch.physicalButtons.insert(code).inserted else { return }
                        } else if scratch.physicalButtons.remove(code) == nil {
                            return
                        }
                        scratch.lastGcMouseInputTs = CACurrentMediaTime()
                        if store.externalMouseMode == .gameRelativeLocked && isLocked {
                            bridge.sendMouseButton(code, pressed: pressed)
                        } else {
                            bridge.sendMouseButtonAt(x: Float(cursor.norm.x), y: Float(cursor.norm.y), button: code, pressed: pressed)
                        }
                        if code == 1 && !pressed && store.fullscreenWindowGuideActive {
                            store.fullscreenWindowGuideActive = false
                            if store.externalMouseMode == .gameRelativeLocked && isLocked {
                                bridge.toggleWindowFullscreen(atX: -1, y: -1)
                            } else {
                                bridge.toggleWindowFullscreen(atX: Float(cursor.norm.x), y: Float(cursor.norm.y))
                            }
                        }
                    }
                }
            }
        }
    }

    private static func hidUsageToWinVk(_ usage: CFIndex) -> UInt32? {
        switch usage {
        case 0x04...0x1D: return UInt32(0x41 + (usage - 0x04)) // A..Z
        case 0x1E...0x26: return UInt32(0x31 + (usage - 0x1E)) // 1..9
        case 0x27: return 0x30 // 0
        case 0x28: return 0x0D // Enter
        case 0x29: return 0x1B // Esc
        case 0x2A: return 0x08 // Backspace
        case 0x2B: return 0x09 // Tab
        case 0x2C: return 0x20 // Space
        case 0x2D: return 0xBD // -
        case 0x2E: return 0xBB // =
        case 0x2F: return 0xDB // [
        case 0x30: return 0xDD // ]
        case 0x31: return 0xDC // \
        case 0x33: return 0xBA // ;
        case 0x34: return 0xDE // '
        case 0x35: return 0xC0 // `
        case 0x36: return 0xBC // ,
        case 0x37: return 0xBE // .
        case 0x38: return 0xBF // /
        case 0x39: return 0x14 // Caps
        case 0x3A...0x45: return UInt32(0x70 + (usage - 0x3A)) // F1..F12
        case 0x46: return 0x2C // PrintScreen
        case 0x47: return 0x91 // ScrollLock
        case 0x48: return 0x13 // Pause
        case 0x49: return 0x2D // Ins
        case 0x4A: return 0x24 // Home
        case 0x4B: return 0x21 // PgUp
        case 0x4C: return 0x2E // Del
        case 0x4D: return 0x23 // End
        case 0x4E: return 0x22 // PgDn
        case 0x4F: return 0x27 // Right
        case 0x50: return 0x25 // Left
        case 0x51: return 0x28 // Down
        case 0x52: return 0x26 // Up
        case 0x53: return 0x90 // NumLock
        case 0x54: return 0x6F // Numpad /
        case 0x55: return 0x6A // Numpad *
        case 0x56: return 0x6D // Numpad -
        case 0x57: return 0x6B // Numpad +
        case 0x58: return 0x0D // Numpad Enter
        case 0x59...0x61: return UInt32(0x61 + (usage - 0x59)) // Numpad 1..9
        case 0x62: return 0x60 // Numpad 0
        case 0x63: return 0x6E // Numpad .
        case 0x65: return 0x5D // Apps / Context Menu
        case 0x68...0x73: return UInt32(0x7C + (usage - 0x68)) // F13..F24
        case 0xE0: return 0xA2 // Left Ctrl
        case 0xE1: return 0xA0 // Left Shift
        case 0xE2: return 0xA4 // Left Alt
        case 0xE3: return 0x5B // Left Win/Cmd
        case 0xE4: return 0xA3 // Right Ctrl
        case 0xE5: return 0xA1 // Right Shift
        case 0xE6: return 0xA5 // Right Alt
        case 0xE7: return 0x5C // Right Win/Cmd
        default: return nil
        }
    }

    // Reconcile the visible hotspot before either a pointer stroke or a button down.
    // The arrow can be clipped to the stage while the original desktop point is offscreen.
    private func alignVisibleCursor() {
        guard shouldUseLocalVirtualCursor, zoomScale > 1.01 || keyboardPanY != 0 else { return }
        let bw = stageSize.width
        let bh = stageSize.height
        guard bw > 1, bh > 1 else { return }
        let viewport = IOSRemoteViewportGeometry(size: stageSize, aspect: liveAspect, zoom: zoomScale, pan: panOffset, keyboardY: keyboardPanY)
        guard !viewport.visibleClip.isEmpty else { return }
        let old = cursorModel.norm
        let visible = viewport.normalizedPoint(viewport.clampedScreenPoint(viewport.screenPoint(old)))
        if visible != old { cursorModel.norm = visible }
    }

    private func handleOrbButton(_ button: UInt32, _ pressed: Bool) {
        let scratch = touchScratch
        if pressed {
            guard !store.viewOnly, !scratch.pencilDown,
                  !(button == 1 && scratch.dragMouseDownSent),
                  scratch.orbButtonsDown.insert(button).inserted else { return }
            alignVisibleCursor()
            scratch.orbOwnsClick = true
            scratch.isPotentialDoubleTapDrag = false
            scratch.lastTapEndTs = 0
            scratch.longPressTask?.cancel()
            cancelLongPressHalo()
        } else if scratch.orbButtonsDown.remove(button) == nil {
            return
        }
        if button == 3 { middleButtonHeld = pressed }
        if !shouldUseLocalVirtualCursor {
            bridge.sendMouseButton(button, pressed: pressed)
        } else {
            bridge.sendMouseButtonAt(x: Float(cursorModel.norm.x), y: Float(cursorModel.norm.y),
                                     button: button, pressed: pressed)
        }
    }

    // Pencil ink bypasses tap recognition, pointer acceleration and scroll handling.
    private func handlePencil(x: Float, y: Float, phase: UITouch.Phase) {
        guard !store.viewOnly, bridge.isConnected else {
            if touchScratch.pencilDown { releaseHeldDragIfNeeded() }
            return
        }
        switch phase {
        case .began:
            releaseHeldDragIfNeeded()
            if touchScratch.orbButtonsDown.contains(1) {
                handleOrbButton(1, false)
            }
            cancelLongPressHalo()
            touchScratch.lastTapEndTs = 0
            touchScratch.pencilDown = true
            bridge.sendMouseButtonAt(x: x, y: y, button: 1, pressed: true)
        case .moved:
            guard touchScratch.pencilDown else { return }
            bridge.sendPenSample(x: x, y: y)
        case .ended, .cancelled:
            guard touchScratch.pencilDown else { return }
            touchScratch.pencilDown = false
            bridge.sendMouseButtonAt(x: x, y: y, button: 1, pressed: false)
        default:
            return
        }
        cursorModel.norm = CGPoint(x: CGFloat(x), y: CGFloat(y))
    }

    private func handleCanvasTouch(x: Float, y: Float, relDx: Float, relDy: Float, viewPt: CGPoint, phase: UITouch.Phase, timestamp: TimeInterval) {
        guard !store.viewOnly, !touchScratch.pencilDown else { return }
        if phase == .began && store.activePointerSource != .touchVirtual {
            store.activePointerSource = .touchVirtual
            syncHostCursorVisibility()
        }
        let pt = CGPoint(x: CGFloat(x), y: CGFloat(y))
        let pointerSlop: CGFloat = QlinkOrientationManager.isPad && usesTrackpad ? 5 : 6

        switch phase {
        case .began:
            edgePanDriver.stop(reset: false)
            if usesTrackpad || store.precisionPointerMode { alignVisibleCursor() }
            let nowTs = CACurrentMediaTime()
            touchScratch.touchStartTs = nowTs
            touchScratch.lastTouchMoveTime = timestamp
            touchScratch.touchDownViewPt = viewPt
            touchScratch.touchMaxDispPt = 0
            touchScratch.touchMovedDist = 0
            touchScratch.touchMovedPt = 0
            touchScratch.smoothedPointerVel = 0
            touchScratch.peakVelocityPtPerSec = 0
            touchScratch.longPressFired = false
            touchScratch.dragMouseDownSent = false
            touchScratch.isOneFingerScrolling = false
            touchScratch.isZoomPanning = false
            touchScratch.oneFingerScrollAccumX = 0
            touchScratch.oneFingerScrollAccumY = 0
            touchScratch.lastScrollViewPt = viewPt
            touchScratch.longPressTask?.cancel()
            touchScratch.longPressTask = nil
            cancelLongPressHalo()

            touchScratch.orbOwnsClick = !touchScratch.orbButtonsDown.isEmpty
            if touchScratch.orbOwnsClick {
                touchScratch.isPotentialDoubleTapDrag = false
                touchScratch.lastTapEndTs = 0
                return
            }
            let dtSinceLastTap = nowTs - touchScratch.lastTapEndTs
            let distFromLastTap = hypot(viewPt.x - touchScratch.lastTapViewPt.x, viewPt.y - touchScratch.lastTapViewPt.y)
            let validDoubleTapHold = touchScratch.lastTapEndTs > 0 && dtSinceLastTap <= 0.36 && distFromLastTap <= 20
            touchScratch.lastTapEndTs = 0

            if !usesTrackpad {
                guard !store.tabletTouchMode else { return }
                let scratch = touchScratch
                // Keep both clicks on one host pixel, including on high-DPI desktops.
                if !validDoubleTapHold {
                    scratch.tapAnchorNorm = store.precisionPointerMode ? cursorModel.norm : pt
                }
                scratch.oneFingerScrollAnchored = false
                scratch.isPotentialDoubleTapDrag = validDoubleTapHold
                if !validDoubleTapHold { startLongPressHalo(at: viewPt, durationSec: 0.38) }
                scratch.longPressTask = Task { @MainActor in
                    try? await Task.sleep(nanoseconds: validDoubleTapHold ? 120_000_000 : 380_000_000)
                    guard !Task.isCancelled, !scratch.dragMouseDownSent, !scratch.pencilDown,
                          !scratch.isOneFingerScrolling, !scratch.isZoomPanning,
                          !dragButtonHeld, !store.viewOnly, scratch.touchMaxDispPt <= 10 else { return }
                    scratch.longPressFired = true
                    cursorModel.norm = scratch.tapAnchorNorm
                    confirmLongPressHalo(at: viewPt)
                    let useRightClick = !validDoubleTapHold
                        && !store.precisionPointerMode
                        && store.directTouchLongPressAction == .rightClick
                    if useRightClick {
                        store.triggerHapticLock()
                        bridge.sendMouseButtonAt(x: Float(scratch.tapAnchorNorm.x),
                                                 y: Float(scratch.tapAnchorNorm.y), button: 2, pressed: true)
                        bridge.sendMouseButtonAt(x: Float(scratch.tapAnchorNorm.x),
                                                 y: Float(scratch.tapAnchorNorm.y), button: 2, pressed: false)
                    } else {
                        scratch.dragMouseDownSent = true
                        dragButtonHeld = true
                        store.triggerHapticClick()
                        bridge.sendMouseButtonAt(x: Float(scratch.tapAnchorNorm.x),
                                                 y: Float(scratch.tapAnchorNorm.y), button: 1, pressed: true)
                    }
                }
            } else {
                // Virtual mouse pointer mode: supports both double-tap-hold AND anti-misfire
                // single-finger stationary long-press (460ms, <= 12pt jitter) for dragging images/text.
                touchScratch.tapAnchorNorm = cursorModel.norm
                touchScratch.isPotentialDoubleTapDrag = validDoubleTapHold
                let scratch = touchScratch
                scratch.longPressTask = Task { @MainActor in
                    try? await Task.sleep(nanoseconds: 460_000_000)
                    guard !Task.isCancelled,
                          !scratch.longPressFired,
                          !dragButtonHeld,
                          !store.viewOnly,
                          scratch.touchMaxDispPt < 12.0,
                          scratch.touchMovedPt < 12.0 else { return }
                    scratch.longPressFired = true
                    dragButtonHeld = true
                    scratch.dragMouseDownSent = true
                    store.triggerHapticClick()
                    bridge.sendMouseButtonAt(x: Float(cursorModel.norm.x), y: Float(cursorModel.norm.y), button: 1, pressed: true)
                }
            }

        case .moved:
            let dt = max(0.004, min(0.05, timestamp - touchScratch.lastTouchMoveTime))
            touchScratch.lastTouchMoveTime = timestamp
            let fitted = IOSRemoteViewportGeometry(size: stageSize, aspect: liveAspect).fittedRect
            let vidW = fitted.width
            let vidH = fitted.height
            let dxPt = CGFloat(relDx) * vidW * max(1.0, zoomScale)
            let dyPt = CGFloat(relDy) * vidH * max(1.0, zoomScale)
            let stepPt = hypot(dxPt, dyPt)
            let dispFromDown = hypot(viewPt.x - touchScratch.touchDownViewPt.x, viewPt.y - touchScratch.touchDownViewPt.y)
            if dispFromDown > touchScratch.touchMaxDispPt {
                touchScratch.touchMaxDispPt = dispFromDown
            }
            let instVel = stepPt / CGFloat(dt)
            if instVel > touchScratch.peakVelocityPtPerSec {
                touchScratch.peakVelocityPtPerSec = instVel
            }
            // Stationary sub-pixel tremor deadzone prevents pointer drift while aiming or lifting off
            if touchScratch.dragMouseDownSent && touchScratch.touchMaxDispPt <= 3.5 { return }
            if !touchScratch.dragMouseDownSent && !touchScratch.orbOwnsClick && touchScratch.touchMaxDispPt < pointerSlop &&
                (usesTrackpad || store.precisionPointerMode || stepPt < 0.35) {
                return
            }
            let stepMag = CGFloat(hypot(relDx, relDy))
            touchScratch.touchMovedDist += stepMag
            touchScratch.touchMovedPt += stepPt

            if usesTrackpad {
                if touchScratch.touchMaxDispPt >= pointerSlop {
                    touchScratch.longPressTask?.cancel()
                }
                if touchScratch.isPotentialDoubleTapDrag && !dragButtonHeld && touchScratch.touchMaxDispPt >= 7.0 {
                    dragButtonHeld = true
                    touchScratch.dragMouseDownSent = true
                    store.triggerHapticClick()
                    bridge.sendMouseButtonAt(x: Float(touchScratch.tapAnchorNorm.x), y: Float(touchScratch.tapAnchorNorm.y), button: 1, pressed: true)
                }
                // EMA-smoothed 3-zone natural trackpad S-curve:
                // Precision (<45 pt/s): 0.70x..1.0x | Natural (45..240): 1.0x..1.38x | Fast flick (>240): up to 2.55x
                let rawVel = stepPt / CGFloat(dt)
                touchScratch.smoothedPointerVel = touchScratch.smoothedPointerVel == 0 ? rawVel : (touchScratch.smoothedPointerVel * 0.52 + rawVel * 0.48)
                let vel = touchScratch.smoothedPointerVel
                let baseGain = CGFloat(store.pointerSpeed)
                let accel: CGFloat
                if store.smartMouseEnabled {
                    if QlinkOrientationManager.isPad {
                        // A bounded continuous curve avoids large jumps on batched iPad events.
                        accel = 0.85 + 0.55 * vel / (vel + 360)
                    } else if vel < 45.0 {
                        accel = 0.70 + (vel / 45.0) * 0.30
                    } else if vel < 240.0 {
                        accel = 1.0 + ((vel - 45.0) / 195.0) * 0.38
                    } else {
                        accel = 1.38 + min(1.17, (vel - 240.0) / 520.0)
                    }
                } else {
                    accel = 1.0
                }
                let gain = baseGain * accel
                let aspect = max(0.3, min(4.0, liveAspect))
                // Geometric-mean reference span balances landscape horizontal reach with portrait vertical precision
                let refSpan = max(160.0, sqrt(vidW * vidH) * max(1.0, zoomScale))
                let horizontalGain = QlinkOrientationManager.isPad ? gain : gain * 1.12
                let next = CGPoint(
                    x: min(1, max(0, cursorModel.norm.x + dxPt * horizontalGain / (refSpan * sqrt(aspect)))),
                    y: min(1, max(0, cursorModel.norm.y + (dyPt / (refSpan / sqrt(aspect))) * gain))
                )
                cursorModel.norm = next
                autoPanViewportForCursor(next, pointerDown: true)
                bridge.sendMouseAbs(x: Float(next.x), y: Float(next.y))
            } else if store.precisionPointerMode {
                // Keep click slop separate from relative motion.
                if !touchScratch.dragMouseDownSent {
                    if touchScratch.isPotentialDoubleTapDrag && touchScratch.touchMaxDispPt > 8.0 {
                        touchScratch.longPressTask?.cancel()
                        touchScratch.longPressTask = nil
                        cancelLongPressHalo()
                        dragButtonHeld = true
                        touchScratch.dragMouseDownSent = true
                        store.triggerHapticClick()
                        bridge.sendMouseButtonAt(x: Float(touchScratch.tapAnchorNorm.x), y: Float(touchScratch.tapAnchorNorm.y), button: 1, pressed: true)
                    } else if !touchScratch.isPotentialDoubleTapDrag && touchScratch.touchMaxDispPt >= pointerSlop {
                        touchScratch.longPressTask?.cancel()
                        touchScratch.longPressTask = nil
                        cancelLongPressHalo()
                    }
                }
                let next = CGPoint(
                    x: min(1, max(0, cursorModel.norm.x + CGFloat(relDx))),
                    y: min(1, max(0, cursorModel.norm.y + CGFloat(relDy)))
                )
                cursorModel.norm = next
                autoPanViewportForCursor(next, pointerDown: true)
                bridge.sendMouseAbs(x: Float(next.x), y: Float(next.y))
            } else if !store.tabletTouchMode {
                // Phone Direct Touch:
                // - Double-tap & move: atomic left-button drag
                // - 1-finger swipe (>8pt) when ZOOMED (scale > 1.01): smoothly pans the zoomed viewport like iOS Photos!
                // - 1-finger swipe (>8pt) when UNZOOMED (scale <= 1.01): phone-native smooth 1-finger inertial scroll!
                if !touchScratch.dragMouseDownSent && !touchScratch.longPressFired {
                    if touchScratch.isPotentialDoubleTapDrag && touchScratch.touchMaxDispPt > 8.0 {
                        touchScratch.longPressTask?.cancel()
                        touchScratch.longPressTask = nil
                        cancelLongPressHalo()
                        dragButtonHeld = true
                        touchScratch.dragMouseDownSent = true
                        cursorModel.norm = touchScratch.tapAnchorNorm
                        store.triggerHapticClick()
                        bridge.sendMouseButtonAt(x: Float(touchScratch.tapAnchorNorm.x), y: Float(touchScratch.tapAnchorNorm.y), button: 1, pressed: true)
                    } else if !touchScratch.isPotentialDoubleTapDrag && (touchScratch.isOneFingerScrolling || touchScratch.isZoomPanning || touchScratch.touchMaxDispPt > 8.0) {
                        touchScratch.longPressTask?.cancel()
                        touchScratch.longPressTask = nil
                        cancelLongPressHalo()

                        let stepXRaw = viewPt.x - touchScratch.lastScrollViewPt.x
                        let stepYRaw = viewPt.y - touchScratch.lastScrollViewPt.y
                        touchScratch.lastScrollViewPt = viewPt

                        if zoomScale > 1.01 {
                            touchScratch.isZoomPanning = true
                            // The layer is clipped to the fitted image, not the entire stage.
                            // In a tall portrait stage the old formula erroneously disabled vertical pan.
                            let viewport = IOSRemoteViewportGeometry(size: stageSize, aspect: liveAspect, zoom: zoomScale)
                            panOffset = viewport.clampedPan(CGPoint(x: panOffset.x + stepXRaw,
                                                                    y: panOffset.y + stepYRaw))
                        } else {
                            touchScratch.isOneFingerScrolling = true
                            var stepX = stepXRaw
                            var stepY = stepYRaw
                            // 2.2:1 dominant-axis lock prevents accidental horizontal drift during vertical scroll
                            if abs(stepY) > abs(stepX) * 2.2 {
                                stepX = 0
                            } else if abs(stepX) > abs(stepY) * 2.2 {
                                stepY = 0
                            }
                            touchScratch.oneFingerScrollAccumX += stepX
                            touchScratch.oneFingerScrollAccumY += stepY
                            let threshold: CGFloat = 9.5
                            var wx: Int32 = 0
                            var wy: Int32 = 0
                            if abs(touchScratch.oneFingerScrollAccumY) >= threshold {
                                let ticks = Int32(touchScratch.oneFingerScrollAccumY / threshold)
                                wy = ticks * 40
                                touchScratch.oneFingerScrollAccumY -= CGFloat(ticks) * threshold
                            }
                            if abs(touchScratch.oneFingerScrollAccumX) >= threshold {
                                let ticks = Int32(touchScratch.oneFingerScrollAccumX / threshold)
                                wx = -ticks * 40
                                touchScratch.oneFingerScrollAccumX -= CGFloat(ticks) * threshold
                            }
                            if wx != 0 || wy != 0 {
                                if !touchScratch.oneFingerScrollAnchored {
                                    touchScratch.oneFingerScrollAnchored = true
                                    bridge.sendMouseAbs(
                                        x: Float(touchScratch.tapAnchorNorm.x),
                                        y: Float(touchScratch.tapAnchorNorm.y)
                                    )
                                }
                                bridge.sendMouseWheel(dx: wx, dy: wy)
                            }
                        }
                    }
                }

                if touchScratch.dragMouseDownSent {
                    cursorModel.norm = pt
                    autoPanViewportForCursor(pt, pointerDown: true)
                    bridge.sendMouseAbs(x: x, y: y)
                }
            }

        case .ended:
            touchScratch.longPressTask?.cancel()
            touchScratch.longPressTask = nil
            cancelLongPressHalo()
            edgePanDriver.endPointer()
            let nowTs = CACurrentMediaTime()
            let totalDur = nowTs - touchScratch.touchStartTs
            let dispFromDown = hypot(viewPt.x - touchScratch.touchDownViewPt.x, viewPt.y - touchScratch.touchDownViewPt.y)
            let finalMaxDisp = max(touchScratch.touchMaxDispPt, dispFromDown)

            if dragButtonHeld || touchScratch.dragMouseDownSent {
                if !usesTrackpad && !store.precisionPointerMode && finalMaxDisp > 3.5 {
                    cursorModel.norm = pt
                }
                releaseHeldDragIfNeeded()
                touchScratch.isPotentialDoubleTapDrag = false
            } else if touchScratch.orbOwnsClick {
                // The floating button owns both edges, even if it was released first.
                touchScratch.lastTapEndTs = 0
            } else if !usesTrackpad && store.precisionPointerMode {
                if !touchScratch.longPressFired && finalMaxDisp < pointerSlop {
                    let clickNorm = touchScratch.tapAnchorNorm
                    let cx = Float(clickNorm.x)
                    let cy = Float(clickNorm.y)
                    store.triggerHapticClick()
                    bridge.sendMouseButtonAt(x: cx, y: cy, button: 1, pressed: true)
                    bridge.sendMouseButtonAt(x: cx, y: cy, button: 1, pressed: false)
                    if store.showKeyboard || imeKeyboardHeight > 16 {
                        followKeyboardTarget()
                    }
                    touchScratch.lastTapEndTs = touchScratch.isPotentialDoubleTapDrag ? 0 : nowTs
                    touchScratch.lastTapViewPt = touchScratch.touchDownViewPt
                    touchScratch.lastTapAtDate = Date()
                    maybeShowTextFieldPill()
                    if store.fullscreenWindowGuideActive {
                        triggerFullscreenWindow(atX: cx, y: cy)
                    }
                }
            } else if !usesTrackpad && !store.tabletTouchMode {
                // Zero tap/long-press dead-zone: if finger lifts before 380ms long-press fires and displacement <= 12pt,
                // ALWAYS execute atomic tap with soft ripple + haptic!
                if !touchScratch.longPressFired
                    && !touchScratch.isOneFingerScrolling
                    && !touchScratch.isZoomPanning
                    && finalMaxDisp <= 12.0 {
                    let clickNorm = touchScratch.tapAnchorNorm
                    let cx = Float(clickNorm.x)
                    let cy = Float(clickNorm.y)
                    cursorModel.norm = clickNorm
                    triggerTapRipple(at: touchScratch.touchDownViewPt)
                    store.triggerHapticClick()
                    bridge.sendMouseButtonAt(x: cx, y: cy, button: 1, pressed: true)
                    bridge.sendMouseButtonAt(x: cx, y: cy, button: 1, pressed: false)
                    if store.showKeyboard || imeKeyboardHeight > 16 {
                        followKeyboardTarget()
                    }
                    touchScratch.lastTapEndTs = touchScratch.isPotentialDoubleTapDrag ? 0 : nowTs
                    touchScratch.lastTapViewPt = touchScratch.touchDownViewPt
                    touchScratch.lastTapAtDate = Date()
                    maybeShowTextFieldPill()
                    if store.fullscreenWindowGuideActive {
                        triggerFullscreenWindow(atX: cx, y: cy)
                    }
                }
            } else if !touchScratch.longPressFired && finalMaxDisp < pointerSlop && totalDur <= 0.38 {
                let clickNorm = touchScratch.tapAnchorNorm
                let cx = Float(clickNorm.x)
                let cy = Float(clickNorm.y)
                cursorModel.norm = clickNorm
                bridge.sendMouseButtonAt(x: cx, y: cy, button: 1, pressed: true)
                bridge.sendMouseButtonAt(x: cx, y: cy, button: 1, pressed: false)
                if store.showKeyboard || imeKeyboardHeight > 16 {
                    followKeyboardTarget()
                }
                touchScratch.lastTapEndTs = touchScratch.isPotentialDoubleTapDrag ? 0 : nowTs
                touchScratch.lastTapViewPt = touchScratch.touchDownViewPt
                if store.fullscreenWindowGuideActive {
                    triggerFullscreenWindow(atX: cx, y: cy)
                }
            }
            touchScratch.isPotentialDoubleTapDrag = false
            touchScratch.isZoomPanning = false

        default:
            cancelLongPressHalo()
            edgePanDriver.stop(reset: false)
            releaseHeldDragIfNeeded()
            touchScratch.isPotentialDoubleTapDrag = false
            touchScratch.isOneFingerScrolling = false
            touchScratch.isZoomPanning = false
            touchScratch.longPressFired = false
            touchScratch.lastTapEndTs = 0
            touchScratch.touchMaxDispPt = 0
            touchScratch.touchMovedPt = 0
            touchScratch.touchMovedDist = 0
            touchScratch.peakVelocityPtPerSec = 0
            touchScratch.oneFingerScrollAccumX = 0
            touchScratch.oneFingerScrollAccumY = 0
        }
    }

    private static func currentWindowSafeInsets() -> UIEdgeInsets {
        let scenes = UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }
        let win = scenes.flatMap { $0.windows }.first(where: { $0.isKeyWindow }) ?? scenes.first?.windows.first
        return win?.safeAreaInsets ?? .zero
    }

    private static func currentInterfaceOrientation() -> UIInterfaceOrientation {
        let scenes = UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }
        let activeScene = scenes.first(where: { $0.activationState == .foregroundActive }) ?? scenes.first
        return activeScene?.interfaceOrientation ?? .unknown
    }

    var body: some View {
        applyInputAndLifecycleModifiers(
            applyHostAndSessionModifiers(
                applyHardwareAndConnectionModifiers(shellCoreContent)
            )
        )
    }

    private var shellCoreContent: some View {
        ZStack {
            Color.black.ignoresSafeArea()

            // Measure live SwiftUI safeAreaInsets ONCE (reactive to rotation, Split View, Stage Manager)
            // so the full-screen remote video canvas uses `.ignoresSafeArea(.container)` with zero double deduction.
            // Ignore `.keyboard` on this probe so drawer/auth password IME never inflates hardware safe insets by +300pt.
            Color.clear
                .background(
                    GeometryReader { safeGeo in
                        Color.clear
                            .onAppear {
                                hasMeasuredSafeInsets = true
                                if measuredSafeInsets != safeGeo.safeAreaInsets {
                                    measuredSafeInsets = safeGeo.safeAreaInsets
                                }
                            }
                            .onChange(of: safeGeo.safeAreaInsets) { newInsets in
                                hasMeasuredSafeInsets = true
                                if measuredSafeInsets != newInsets {
                                    measuredSafeInsets = newInsets
                                }
                            }
                    }
                )
                .ignoresSafeArea(.keyboard)
                .allowsHitTesting(false)

            GeometryReader { shellGeo in
                let shellSize = shellGeo.size
                let isPad = QlinkOrientationManager.isPad
                let effectiveLandscape = shellSize.width > shellSize.height
                let winSafe = Self.currentWindowSafeInsets()
                let safeInsets: EdgeInsets = hasMeasuredSafeInsets
                    ? measuredSafeInsets
                    : EdgeInsets(top: winSafe.top, leading: winSafe.left, bottom: winSafe.bottom, trailing: winSafe.right)
                let imeActive = imeKeyboardHeight > 24
                let hideOverlayChrome = store.hostUpdateActive
                    || isCaptureBlockedByWinlogonService
                    || store.showGuideOverlay
                    || store.backgroundSuspendState != .active
                let showControlBars = bridge.isConnected && bridge.hasFirstVideoFrame
                    && !hideOverlayChrome && !store.viewOnly && !store.toolbarCollapsed
                    && !store.showKeyboard && !imeActive && !store.showKeymapEditor
                let bottomBarContentH: CGFloat = isPad ? 52 : 44
                let rightRailContentW: CGFloat = isPad ? 58 : 48
                let bottomReserve: CGFloat = (!effectiveLandscape && showControlBars) ? bottomBarContentH : 0
                let portraitFixedMouseBottomReserve: CGFloat = (!effectiveLandscape && !store.viewOnly) ? bottomBarContentH : 0
                let rightReserve: CGFloat = (effectiveLandscape && showControlBars) ? rightRailContentW : 0
                let bottomBarTotalReserve: CGFloat = (!effectiveLandscape && showControlBars) ? (bottomBarContentH + safeInsets.bottom) : 0
                let rightRailTotalReserve: CGFloat = (effectiveLandscape && showControlBars) ? (rightRailContentW + safeInsets.trailing) : 0
                let screenLong = max(shellSize.width, shellSize.height)
                let landscapeDrawerWidth: CGFloat = isPad
                    ? min(392, max(348, shellSize.width * 0.32))
                    : min(336, max(308, screenLong * 0.39))
                // Default Edge-to-Edge full-screen canvas (zero black bars; interactive controls stay in safeInsets).
                // When user explicitly enables `adaptiveNotchAvoidance`, deduct ONLY the single side containing the
                // Dynamic Island / Notch according to active `UIWindowScene.interfaceOrientation` (never both sides!).
                let ifaceOrient = interfaceOrientation != .unknown ? interfaceOrientation : Self.currentInterfaceOrientation()
                let notchLead: CGFloat = {
                    guard store.adaptiveNotchAvoidance && effectiveLandscape else { return 0 }
                    if ifaceOrient == .landscapeRight { return safeInsets.leading }
                    if ifaceOrient == .landscapeLeft { return 0 }
                    return safeInsets.leading >= safeInsets.trailing ? safeInsets.leading : 0
                }()
                let notchTrail: CGFloat = {
                    guard store.adaptiveNotchAvoidance && effectiveLandscape else { return 0 }
                    if ifaceOrient == .landscapeLeft { return safeInsets.trailing }
                    if ifaceOrient == .landscapeRight { return 0 }
                    return safeInsets.trailing > safeInsets.leading ? safeInsets.trailing : 0
                }()
                let notchTop: CGFloat = (store.adaptiveNotchAvoidance && !effectiveLandscape) ? safeInsets.top : 0
                let videoTrailPad = max(rightRailTotalReserve, notchTrail)
                let hudTopPad = max(0, safeInsets.top - notchTop) + 8
                let hudLeadPad = max(0, safeInsets.leading - notchLead) + (store.adaptiveNotchAvoidance ? 12 : 8)
                let zoomTrailPad = max(0, safeInsets.trailing - videoTrailPad) + (store.adaptiveNotchAvoidance ? 12 : 8)

                ZStack {
                    videoAndOverlaysStage(
                        hudTopPad: hudTopPad,
                        hudLeadPad: hudLeadPad,
                        zoomTrailPad: zoomTrailPad,
                        // Only the visual status rows use this correction. The buttons and the stage
                        // retain their original bounds, even when controls are hidden before the first frame.
                        statusCenterShift: WaitingStatusGeometry.centerShift(trailingReserve: videoTrailPad,
                                                                         bottomReserve: bottomBarTotalReserve,
                                                                         safeTrailing: safeInsets.trailing,
                                                                         safeBottom: safeInsets.bottom),
                        connectingInsets: EdgeInsets(top: max(0, safeInsets.top - notchTop),
                                                     leading: max(0, safeInsets.leading - notchLead),
                                                     bottom: max(0, safeInsets.bottom - bottomBarTotalReserve),
                                                     trailing: max(0, safeInsets.trailing - videoTrailPad))
                    )
                        .padding(.leading, notchLead)
                        .padding(.trailing, videoTrailPad)
                        .padding(.top, notchTop)
                        .padding(.bottom, bottomBarTotalReserve)
                        // Isolate video GeometryReader / AVSampleBufferDisplayLayer from keyboard & Chinese IME
                        // candidate-bar height animations (eliminates `ios_vt_hevc_layer_failed` crashes & typing freezes!).
                        .ignoresSafeArea(.keyboard, edges: .bottom)

                // Runtime Virtual Keymap Overlay anchored to the unpadded full-stage coordinate frame
                // (matching IOSKeymapEditorView so keys NEVER drift when toggling bars or exiting the editor!)
                if !hideOverlayChrome
                    && !store.viewOnly
                    && store.keymapEnabled
                    && !store.annotateMode
                    && !store.showKeymapEditor
                    && !store.showDrawer
                    && !store.showKeyboard
                    && !imeActive
                    && !store.isPipMode
                    && bridge.isConnected
                    && bridge.hasFirstVideoFrame {
                    GeometryReader { fullGeo in
                        IOSKeymapRuntimeOverlay(
                            bridge: bridge,
                            store: store,
                            profile: runtimeProfile,
                            onOpenKeyboard: {
                                store.showDrawer = false
                                store.showKeyboard = true
                            },
                            onMouseButton: handleOrbButton,
                            onCameraTransform: { center, factor in
                                let stage = touchScratch.stage as? H264DisplayLayerView.TouchDisplayView
                                stage?.transformFromCamera(center: center, factor: factor)
                            },
                            onCanvasTap: { viewNormX, viewNormY in
                                guard !store.viewOnly else { return }
                                let activeDisp = bridge.displays.first(where: { $0.index == bridge.activeDisplayIndex })
                                let fallbackAspect = activeDisp.map { CGFloat(max(1, $0.width)) / CGFloat(max(1, $0.height)) } ?? (16.0 / 9.0)
                                let effAspect = bridge.hasFirstVideoFrame ? liveAspect : fallbackAspect
                                let fullX = CGFloat(viewNormX) * max(1, fullGeo.size.width)
                                let fullY = CGFloat(viewNormY) * max(1, fullGeo.size.height)
                                let vx = fullX - notchLead
                                let vy = fullY - notchTop
                                guard stageSize.width > 1, stageSize.height > 1 else { return }
                                let viewport = IOSRemoteViewportGeometry(size: stageSize, aspect: effAspect, zoom: zoomScale, pan: panOffset, keyboardY: keyboardPanY)
                                let point = CGPoint(x: vx, y: vy)
                                guard !touchScratch.orbButtonsDown.contains(1), !touchScratch.dragMouseDownSent,
                                      viewport.containsVisible(point) else { return }
                                let normalized = viewport.normalizedPoint(point)
                                let nx = Float(normalized.x)
                                let ny = Float(normalized.y)
                                cursorModel.norm = CGPoint(x: CGFloat(nx), y: CGFloat(ny))
                                bridge.sendMouseButtonAt(x: nx, y: ny, button: 1, pressed: true)
                                bridge.sendMouseButtonAt(x: nx, y: ny, button: 1, pressed: false)
                                if store.fullscreenWindowGuideActive {
                                    triggerFullscreenWindow(atX: nx, y: ny)
                                }
                            },
                            onIndirectPointerTouch: { touches, event, phase in
                                let stage = touchScratch.stage as? H264DisplayLayerView.TouchDisplayView
                                stage?.forwardPointerTouches(touches, event: event, phase: phase)
                            },
                            releaseToken: keymapReleaseToken
                        )
                    }
                    .ignoresSafeArea(.keyboard)
                }

                // Fixed Mouse Buttons + Visual Scroll Slider anchored to the unpadded full-stage coordinate frame
                // (never drifts when toggling toolbar bars; hidden while typing or editing the keymap)
                if !hideOverlayChrome &&
                    !store.viewOnly &&
                    !captureCamera && !store.annotateMode &&
                    (usesTrackpad || store.precisionPointerMode) &&
                    store.showMouseButtons &&
                    !store.showDrawer &&
                    !store.showKeyboard &&
                    !imeActive &&
                    !store.showKeymapEditor &&
                    bridge.isConnected &&
                    bridge.hasFirstVideoFrame {
                    IOSFloatingMouseOrbsView(
                        store: store,
                        isLandscape: effectiveLandscape,
                        safeInsets: safeInsets,
                        rightReserve: rightReserve,
                        bottomReserve: effectiveLandscape ? bottomReserve : portraitFixedMouseBottomReserve,
                        mappedControls: mappedMouseControls,
                        onButton: handleOrbButton,
                        onScroll: { dy in
                            if !store.viewOnly { bridge.sendMouseWheel(dx: 0, dy: dy) }
                        }
                    )
                }

                // Compact Action Drawer (Portrait Expandable 1/3 -> 2/3 BottomSheet / Landscape RightDrawer)
                if store.showDrawer && !hideOverlayChrome {
                    Color.black.opacity(0.28)
                        .ignoresSafeArea()
                        .transition(.opacity)
                        .onTapGesture {
                            if effectiveLandscape {
                                if store.autoHideToolbar == .always {
                                    var tx = Transaction()
                                    tx.disablesAnimations = true
                                    withTransaction(tx) {
                                        store.toolbarCollapsed = true
                                    }
                                }
                                withAnimation(.spring(response: 0.32, dampingFraction: 0.86)) {
                                    store.showDrawer = false
                                    drawerExpanded = false
                                    drawerDragOffset = 0
                                }
                                bumpUiActivity()
                            } else {
                                dismissDrawerSmoothly()
                            }
                        }

                    if !effectiveLandscape {
                        let screenH = max(480, shellSize.height)
                        let bottomBarVisible = !store.toolbarCollapsed && !store.viewOnly
                        // Exact bottom action bar total height (content + bottom safe inset)
                        // so the portrait drawer docks flush onto the bar with ZERO floating gap!
                        let bottomDockInset: CGFloat = bottomBarVisible ? (safeInsets.bottom + (isPad ? 52 : 42)) : 0
                        let compactH = (isPad ? min(440, screenH * 0.40) : max(332, screenH * 0.41)) + bottomDockInset
                        let expandedH = min(
                            screenH - max(safeInsets.top + 60, 84),
                            (isPad ? min(740, screenH * 0.68) : screenH * 0.72) + bottomDockInset
                        )
                        let effectiveExpanded = drawerCanExpand && drawerExpanded
                        let baseH = effectiveExpanded ? expandedH : compactH
                        let rawDelta = drawerDragOffset

                        // Separate height resize (between compactH and expandedH) from GPU-only
                        // vertical slide-out offset so dragging downward NEVER freezes at a hard
                        // min-height or causes layout thrashing / snap-back animation glitches!
                        let heightSpan = max(1, expandedH - compactH)
                        let liveH: CGFloat = {
                            if rawDelta < 0 {
                                // Dragging UP
                                let up = -rawDelta
                                if !drawerCanExpand || effectiveExpanded {
                                    return baseH + up * 0.16
                                }
                                let extra = max(0, up - heightSpan)
                                return min(expandedH, baseH + up) + extra * 0.16
                            } else {
                                // Dragging DOWN: shrink smoothly from expandedH -> compactH first
                                if effectiveExpanded {
                                    return max(compactH, expandedH - rawDelta)
                                }
                                return compactH
                            }
                        }()
                        let dismissOffsetY: CGFloat = {
                            if drawerDismissing {
                                return compactH + 120
                            }
                            if rawDelta > 0 {
                                if effectiveExpanded {
                                    return max(0, rawDelta - heightSpan)
                                }
                                return rawDelta
                            }
                            return 0
                        }()

                        VStack(spacing: 0) {
                            Spacer()
                            VStack(spacing: 0) {
                                // Generous 44pt global-space Apple Sheet Grabber Handle
                                ZStack {
                                    Color.clear.frame(height: 44)
                                    Capsule()
                                        .fill(Color.white.opacity(drawerDragging ? 0.58 : 0.32))
                                        .frame(width: drawerDragging ? 46 : 38, height: 4.5)
                                }
                                .contentShape(Rectangle())
                                .gesture(
                                    DragGesture(minimumDistance: 4, coordinateSpace: .global)
                                        .onChanged { value in
                                            guard !drawerDismissing else { return }
                                            drawerDragging = true
                                            drawerDragOffset = value.translation.height
                                        }
                                        .onEnded { value in
                                            guard !drawerDismissing else { return }
                                            let dy = value.translation.height
                                            let predicted = value.predictedEndTranslation.height
                                            drawerDragging = false

                                            if drawerCanExpand && (dy < -28 || predicted < -70) {
                                                // Expand smoothly to 2/3 height
                                                if !drawerExpanded {
                                                    UIImpactFeedbackGenerator(style: .light).impactOccurred()
                                                }
                                                withAnimation(.spring(response: 0.32, dampingFraction: 0.86)) {
                                                    drawerExpanded = true
                                                    drawerDragOffset = 0
                                                }
                                            } else if effectiveExpanded {
                                                // Expanded state: collapse gracefully to 1/3 height first;
                                                // only dismiss directly if dragged far past compact height.
                                                if dy > expandedH * 0.58 {
                                                    dismissDrawerSmoothly()
                                                } else if dy > 32 || predicted > 85 {
                                                    UIImpactFeedbackGenerator(style: .light).impactOccurred()
                                                    withAnimation(.spring(response: 0.32, dampingFraction: 0.86)) {
                                                        drawerExpanded = false
                                                        drawerDragOffset = 0
                                                    }
                                                } else {
                                                    withAnimation(.spring(response: 0.30, dampingFraction: 0.84)) {
                                                        drawerDragOffset = 0
                                                    }
                                                }
                                            } else {
                                                // Compact 1/3 state: require deliberate pull-down before dismissing,
                                                // and slide seamlessly off-screen instead of snapping back first!
                                                if dy > 96 || (dy > 48 && predicted > 165) {
                                                    dismissDrawerSmoothly()
                                                } else {
                                                    withAnimation(.spring(response: 0.32, dampingFraction: 0.84)) {
                                                        drawerDragOffset = 0
                                                    }
                                                }
                                            }
                                            bumpUiActivity()
                                        }
                                )
                                .onTapGesture {
                                    guard drawerCanExpand else { return }
                                    UIImpactFeedbackGenerator(style: .light).impactOccurred()
                                    withAnimation(.spring(response: 0.34, dampingFraction: 0.86)) {
                                        drawerExpanded.toggle()
                                    }
                                    bumpUiActivity()
                                }

                                IOSRemoteActionDrawerHost(
                                    bridge: bridge,
                                    store: store,
                                    keymapStore: keymapStore,
                                    onRotateScreen: toggleOrientation,
                                    onToggleSound: {
                                        store.soundEnabled.toggle()
                                        onToggleAudioOutput(store.soundEnabled)
                                    },
                                    onToggleRelayReconnect: onToggleRelayReconnect,
                                    onEnterPip: startPiP,
                                    onExitPip: stopPiP,
                                    onExitRemote: performExit,
                                    onCloseDrawer: {
                                        dismissDrawerSmoothly()
                                    },
                                    onTriggerFaceIdUnlock: {
                                        withAnimation(.spring(response: 0.30, dampingFraction: 0.86)) {
                                            store.showDrawer = false
                                            drawerExpanded = false
                                        }
                                        startFaceIdAuthenticationAndUnlock(allowWhenUnlocked: true)
                                    },
                                    onRequestExpand: {
                                        if drawerCanExpand && !drawerExpanded {
                                            withAnimation(.spring(response: 0.34, dampingFraction: 0.86)) {
                                                drawerExpanded = true
                                            }
                                        }
                                    },
                                    onRouteCanExpandChanged: { canExpand in
                                        withAnimation(.spring(response: 0.34, dampingFraction: 0.86)) {
                                            drawerCanExpand = canExpand
                                            if !canExpand {
                                                drawerExpanded = false
                                            }
                                        }
                                    },
                                    embeddedInSheet: true
                                )
                                .padding(.bottom, bottomDockInset)
                            }
                            .frame(maxWidth: isPad ? min(shellSize.width - 32, 560) : .infinity)
                            .frame(height: liveH, alignment: .top)
                            .background(
                                TopRoundedCornersShape(radius: 22)
                                    .fill(RemotePalette.drawerBg.opacity(0.98))
                                    .ignoresSafeArea(edges: .bottom)
                            )
                            .overlay(
                                TopRoundedCornersShape(radius: 22)
                                    .stroke(Color.white.opacity(0.10), lineWidth: 0.6)
                                    .ignoresSafeArea(edges: .bottom)
                            )
                            .clipShape(TopRoundedCornersShape(radius: 22))
                            .offset(y: dismissOffsetY)
                            .transaction { tx in
                                if drawerDragging { tx.animation = nil }
                            }
                            .padding(.horizontal, isPad ? 16 : 0)
                            .padding(.bottom, 0)
                            .transition(.move(edge: .bottom).combined(with: .opacity))
                        }
                    } else {
                        HStack {
                            Spacer()
                            IOSRemoteActionDrawerHost(
                                bridge: bridge,
                                store: store,
                                keymapStore: keymapStore,
                                onRotateScreen: toggleOrientation,
                                onToggleSound: {
                                    store.soundEnabled.toggle()
                                    onToggleAudioOutput(store.soundEnabled)
                                },
                                onToggleRelayReconnect: onToggleRelayReconnect,
                                onEnterPip: startPiP,
                                onExitPip: stopPiP,
                                onExitRemote: performExit,
                                onCloseDrawer: {
                                    if store.autoHideToolbar == .always {
                                        var tx = Transaction()
                                        tx.disablesAnimations = true
                                        withTransaction(tx) {
                                            store.toolbarCollapsed = true
                                        }
                                    }
                                    withAnimation(.spring(response: 0.32, dampingFraction: 0.86)) {
                                        store.showDrawer = false
                                        drawerExpanded = false
                                    }
                                    bumpUiActivity()
                                },
                                onTriggerFaceIdUnlock: {
                                    withAnimation(.spring(response: 0.30, dampingFraction: 0.86)) {
                                        store.showDrawer = false
                                        drawerExpanded = false
                                    }
                                    startFaceIdAuthenticationAndUnlock(allowWhenUnlocked: true)
                                }
                            )
                            .frame(width: landscapeDrawerWidth)
                            .frame(maxHeight: isPad ? min(680, shellSize.height - safeInsets.top - safeInsets.bottom - 24) : .infinity)
                            .padding(.top, max(6, safeInsets.top))
                            .padding(.bottom, max(6, safeInsets.bottom))
                            .padding(.trailing, safeInsets.trailing + ((!store.toolbarCollapsed && !store.viewOnly) ? (isPad ? 68 : 56) : 6))
                            .transition(.move(edge: .trailing).combined(with: .opacity))
                        }
                    }
                }

                // Compact Non-Blocking Draggable & Resizable iPad Handwriting Panel
                if !hideOverlayChrome && QlinkOrientationManager.isPad && store.showFloatingHandwriting && !store.viewOnly && bridge.isConnected {
                    IOSFloatingHandwritingPanel(
                        containerSize: shellSize,
                        safeInsets: safeInsets,
                        bottomDockReserve: imeKeyboardHeight > 0 ? (imeKeyboardHeight + 10) : max(6, safeInsets.bottom),
                        onSend: { text in
                            guard !store.viewOnly, bridge.isConnected else { return 0 }
                            return bridge.sendText(text)
                        },
                        onClose: {
                            withAnimation(.easeOut(duration: 0.16)) {
                                store.showFloatingHandwriting = false
                            }
                        }
                    )
                    .coordinateSpace(name: "handwritingStage")
                    .ignoresSafeArea(.keyboard)
                    .transition(.opacity.combined(with: .scale(scale: 0.94, anchor: .bottomTrailing)))
                }

                // UU-Style Neutral Dark Frosted Liquid Glass Face ID / Touch ID Unlock Capsule
                // (NO × close button, NO solid blue fill, strict single-flight FSM; auto-hides on keyboard/drawer/unlock).
                let unlockPhase = effectiveFaceIdUnlockPhase
                if unlockPhase == .ready || unlockPhase == .authenticating || unlockPhase == .unlocking {
                    faceIdUnlockCapsuleView(
                        phase: unlockPhase,
                        effectiveLandscape: effectiveLandscape,
                        safeInsets: safeInsets
                    )
                    .transition(.opacity.combined(with: .scale(scale: 0.96)))
                    .zIndex(35)
                }

                // Compact Tri-Modal Keyboard (Portrait + Landscape ergonomic layout; toolbar hides into floating orb!)
                if !hideOverlayChrome && store.showKeyboard && !store.viewOnly {
                    VStack {
                        Spacer()
                        IOSTriModalKeyboardPanel(
                            bridge: bridge,
                            store: store,
                            isLandscape: effectiveLandscape
                        ) {
                            withAnimation(.spring(response: 0.28, dampingFraction: 0.86)) {
                                store.showKeyboard = false
                            }
                            bumpUiActivity()
                        }
                        .background(
                            GeometryReader { kbGeo in
                                Color.clear
                                    .onAppear {
                                        customKeyboardHeight = kbGeo.size.height
                                        updateKeyboardViewportPan()
                                    }
                                    .onChange(of: kbGeo.size.height) { newH in
                                        customKeyboardHeight = newH
                                        updateKeyboardViewportPan()
                                    }
                            }
                        )
                        .padding(.horizontal, effectiveLandscape ? max(10, max(safeInsets.leading, safeInsets.trailing)) : 6)
                        .padding(.bottom, imeKeyboardHeight > 0 ? (imeKeyboardHeight + 6) : max(6, safeInsets.bottom))
                        .transition(.move(edge: .bottom).combined(with: .opacity))
                    }
                    .ignoresSafeArea(.keyboard)
                    .zIndex(40)
                }

                // Portrait Bottom Action Bar (only after first video frame — never leak over black connecting screen!)
                if !hideOverlayChrome && bridge.isConnected && bridge.hasFirstVideoFrame && !store.viewOnly && !effectiveLandscape && !store.toolbarCollapsed && !store.showKeyboard && !imeActive && !store.showKeymapEditor {
                    VStack {
                        Spacer()
                        IOSPortraitBottomActionBar(
                            drawerOpen: store.showDrawer,
                            keyboardOpen: store.showKeyboard,
                            safeBottom: safeInsets.bottom,
                            onExit: performExit,
                            onExpandWindows: {
                                if !store.viewOnly { bridge.sendChord(modVk: 0x5B, keyVk: 0x09) }
                                bumpUiActivity()
                            },
                            onShowDesktop: {
                                if !store.viewOnly { bridge.sendChord(modVk: 0x5B, keyVk: 0x44) }
                                bumpUiActivity()
                            },
                            onToggleKeyboard: {
                                withAnimation(.spring(response: 0.28, dampingFraction: 0.86)) {
                                    store.showDrawer = false
                                    drawerExpanded = false
                                    store.showKeyboard.toggle()
                                }
                                bumpUiActivity()
                            },
                            onToggleDrawer: {
                                if store.showDrawer && !drawerDismissing {
                                    dismissDrawerSmoothly()
                                } else {
                                    openDrawerSmoothly()
                                }
                            }
                        )
                    }
                    .ignoresSafeArea(.keyboard)
                    .transition(.move(edge: .bottom).combined(with: .opacity))
                }

                // Landscape Right Action Rail (only after first video frame — never leak over black connecting screen!)
                if !hideOverlayChrome && bridge.isConnected && bridge.hasFirstVideoFrame && !store.viewOnly && effectiveLandscape && !store.toolbarCollapsed && !store.showKeyboard && !imeActive && !store.showKeymapEditor {
                    HStack {
                        Spacer()
                        IOSLandscapeRightActionRail(
                            drawerOpen: store.showDrawer,
                            keyboardOpen: store.showKeyboard,
                            onExit: performExit,
                            onToggleDrawer: {
                                withAnimation(.spring(response: 0.34, dampingFraction: 0.86)) {
                                    store.showKeyboard = false
                                    store.showDrawer.toggle()
                                }
                                bumpUiActivity()
                            },
                            onToggleKeyboard: {
                                withAnimation(.spring(response: 0.28, dampingFraction: 0.86)) {
                                    store.showDrawer = false
                                    store.showKeyboard.toggle()
                                }
                                bumpUiActivity()
                            },
                            onShowDesktop: {
                                if !store.viewOnly { bridge.sendChord(modVk: 0x5B, keyVk: 0x44) }
                                bumpUiActivity()
                            },
                            onExpandWindows: {
                                if !store.viewOnly { bridge.sendChord(modVk: 0x5B, keyVk: 0x09) }
                                bumpUiActivity()
                            }
                        )
                        .padding(.top, max(6, safeInsets.top))
                        .padding(.bottom, max(6, safeInsets.bottom))
                        .padding(.trailing, safeInsets.trailing + 4)
                    }
                    .ignoresSafeArea(.keyboard)
                }

                // Req 14: Watch-Only Mode minimal controls — Annotate & Clear (Rotate/Exit live in the Floating Orb drawer)
                if !hideOverlayChrome && (store.viewOnly || store.annotateMode) && !store.showDrawer && !store.showKeymapEditor && bridge.isConnected && bridge.hasFirstVideoFrame {
                    VStack {
                        HStack {
                            Spacer()
                            HStack(spacing: 8) {
                                Button {
                                    store.annotateMode.toggle()
                                    if !store.annotateMode {
                                        currentAnnStroke.removeAll()
                                        annStrokes.removeAll()
                                        annSentCount = 0
                                    } else {
                                        store.showTransientToast("已开启屏幕批注，在画面滑动即可标注")
                                    }
                                } label: {
                                    HStack(spacing: 4) {
                                        Image(systemName: "pencil.tip.crop.circle")
                                            .font(.system(size: 13, weight: .semibold))
                                        Text(store.annotateMode ? "关闭批注" : "批注")
                                            .font(.system(size: 12, weight: .semibold))
                                    }
                                    .foregroundStyle(.white)
                                    .padding(.horizontal, 11)
                                    .frame(height: 34)
                                    .background((store.annotateMode ? RemotePalette.primaryBlue : Color(white: 0.16)).opacity(0.9), in: Capsule())
                                }
                                .buttonStyle(.plain)

                                if store.annotateMode {
                                    Button {
                                        annStrokes.removeAll()
                                        currentAnnStroke.removeAll()
                                        annSentCount = 0
                                        bridge.clearAnnotations()
                                    } label: {
                                        Text("清除")
                                            .font(.system(size: 12, weight: .semibold))
                                            .foregroundStyle(.white)
                                            .padding(.horizontal, 11)
                                            .frame(height: 34)
                                            .background(Color(white: 0.16).opacity(0.86), in: Capsule())
                                    }
                                    .buttonStyle(.plain)
                                }
                            }
                            .padding(.trailing, safeInsets.trailing + 12)
                            .padding(.top, safeInsets.top + 10)
                        }
                        Spacer()
                    }
                }

                // Req 6 & Item 3: Pure Circular Draggable Floating Toolbar Button
                // Shown in either orientation whenever the toolbar is collapsed, keyboard/IME is open, or in Watch-Only Mode.
                if !hideOverlayChrome && (store.toolbarCollapsed || store.showKeyboard || imeActive || store.viewOnly) && !store.showKeymapEditor && !store.showDrawer && bridge.isConnected && bridge.hasFirstVideoFrame {
                    let keyboardCover = imeKeyboardHeight + (store.showKeyboard ? customKeyboardHeight + 8 : 0)
                    let orbSafeInsets = EdgeInsets(
                        top: effectiveLandscape ? max(safeInsets.top, 48) : safeInsets.top,
                        leading: safeInsets.leading,
                        bottom: max(safeInsets.bottom, keyboardCover),
                        trailing: safeInsets.trailing
                    )
                    GeometryReader { orbGeo in
                        IOSFloatingControlOrb(
                            canvasSize: orbGeo.size,
                            safeInsets: orbSafeInsets,
                            isLandscape: effectiveLandscape,
                            avoidKeyboardBottom: store.showKeyboard || imeActive,
                            onExpandToolbar: {
                                if store.viewOnly {
                                    openDrawerSmoothly()
                                } else if store.showKeyboard || imeActive {
                                    UIApplication.shared.sendAction(#selector(UIResponder.resignFirstResponder), to: nil, from: nil, for: nil)
                                    withAnimation(.spring(response: 0.28, dampingFraction: 0.86)) {
                                        store.showKeyboard = false
                                        if store.autoHideToolbar != .always {
                                            store.toolbarCollapsed = false
                                        }
                                    }
                                    bumpUiActivity()
                                } else if effectiveLandscape {
                                    if store.autoHideToolbar != .always {
                                        withAnimation(.spring(response: 0.28, dampingFraction: 0.86)) {
                                            store.toolbarCollapsed = false
                                        }
                                    }
                                    openDrawerSmoothly()
                                } else {
                                    withAnimation(.spring(response: 0.28, dampingFraction: 0.86)) {
                                        store.toolbarCollapsed = false
                                    }
                                    bumpUiActivity()
                                }
                            }
                        )
                    }
                    .ignoresSafeArea(.keyboard)
                }

            // PiP Active Dimmer
            if store.isPipMode {
                ZStack {
                    Color.black.opacity(0.84).ignoresSafeArea()
                    VStack(spacing: 12) {
                        Image(systemName: "pip.fill").font(.system(size: 30)).foregroundStyle(.white)
                        Text("画面正在以小窗模式呈现").font(.system(size: 14, weight: .medium)).foregroundStyle(.white)
                        Button("恢复全屏画面") { stopPiP() }
                            .font(.system(size: 13, weight: .semibold))
                            .foregroundStyle(.white)
                            .padding(.horizontal, 18)
                            .padding(.vertical, 8)
                            .background(RemotePalette.primaryBlue, in: Capsule())
                    }
                }
            }

            // Compact Top-Center Control Request Capsule ("C 想控制此设备" + 一键断开远控)
            if let nudge = store.controlNudgeBanner {
                VStack {
                    HStack(spacing: 8) {
                        Circle()
                            .fill(Color.orange)
                            .frame(width: 6.5, height: 6.5)
                        Text(nudge)
                            .font(.system(size: 11.5, weight: .semibold))
                            .foregroundStyle(.white)
                            .lineLimit(1)
                        Button {
                            store.controlNudgeBanner = nil
                            performExit()
                        } label: {
                            Text("断开远控")
                                .font(.system(size: 11, weight: .semibold))
                                .foregroundStyle(.white)
                                .padding(.horizontal, 9)
                                .padding(.vertical, 4)
                                .background(Color.red.opacity(0.9), in: Capsule())
                        }
                        .buttonStyle(.plain)
                        Button {
                            withAnimation(.easeOut(duration: 0.18)) {
                                store.controlNudgeBanner = nil
                            }
                        } label: {
                            Image(systemName: "xmark")
                                .font(.system(size: 9, weight: .bold))
                                .foregroundStyle(.white.opacity(0.65))
                                .frame(width: 18, height: 18)
                        }
                        .buttonStyle(.plain)
                    }
                    .padding(.leading, 11)
                    .padding(.trailing, 7)
                    .padding(.vertical, 5.5)
                    .darkLiquidGlass(in: Capsule(), interactive: true)
                    .overlay(
                        Capsule()
                            .strokeBorder(Color.orange.opacity(0.45), lineWidth: 0.8)
                    )
                    .shadow(color: .black.opacity(0.28), radius: 10, y: 3)
                    .padding(.top, safeInsets.top + 10)
                    Spacer()
                }
                .transition(.move(edge: .top).combined(with: .opacity))
            }

            // Unified Super-Resolution Switching Loading Pill (shifts into left canvas when landscape drawer is open)
            if !hideOverlayChrome, let srLoading = store.superResLoadingLabel {
                VStack {
                    HStack(spacing: 8) {
                        ProgressView()
                            .controlSize(.small)
                            .tint(.white)
                        Text(srLoading)
                            .font(.system(size: 12.5, weight: .semibold))
                            .foregroundStyle(.white)
                    }
                    .padding(.horizontal, 14)
                    .padding(.vertical, 8)
                    .background(.ultraThinMaterial, in: Capsule())
                    .background(Color.black.opacity(0.45), in: Capsule())
                    .overlay(
                        Capsule()
                            .strokeBorder(RemotePalette.primaryBlue.opacity(0.65), lineWidth: 1)
                    )
                    .shadow(color: .black.opacity(0.32), radius: 12, y: 4)
                    .padding(.top, safeInsets.top + 14)
                    .padding(
                        .trailing,
                        (effectiveLandscape && store.showDrawer)
                            ? (safeInsets.trailing + landscapeDrawerWidth + ((!store.toolbarCollapsed && !store.viewOnly) ? 62 : 12))
                            : 0
                    )
                    Spacer()
                }
                .allowsHitTesting(false)
                .transition(.move(edge: .top).combined(with: .opacity))
            }

            // Smart Text-Field Input Pill (appears for 4s in Touch mode when Host reports I-Beam cursor after a tap)
            if !hideOverlayChrome && showTextFieldInputPill && !usesTrackpad && !store.viewOnly && !store.showKeyboard && !imeActive && !store.showDrawer && bridge.isConnected && bridge.hasFirstVideoFrame {
                VStack {
                    Spacer()
                    Button {
                        textFieldPillTask?.cancel()
                        showTextFieldInputPill = false
                        store.triggerHapticClick()
                        withAnimation(.spring(response: 0.28, dampingFraction: 0.86)) {
                            store.showKeyboard = true
                        }
                        bumpUiActivity()
                    } label: {
                        HStack(spacing: 6) {
                            Image(systemName: "keyboard")
                                .font(.system(size: 12, weight: .semibold))
                            Text("输入文字")
                                .font(.system(size: 12.5, weight: .semibold))
                        }
                        .foregroundStyle(.white)
                        .padding(.horizontal, 14)
                        .padding(.vertical, 7.5)
                        .background(RemotePalette.primaryBlue.opacity(0.92), in: Capsule())
                        .overlay(Capsule().strokeBorder(Color.white.opacity(0.24), lineWidth: 0.7))
                        .shadow(color: .black.opacity(0.30), radius: 10, y: 3)
                    }
                    .buttonStyle(.plain)
                    .padding(.bottom, max(24, bottomBarTotalReserve + 18))
                }
                .transition(.move(edge: .bottom).combined(with: .opacity))
            }

            // Active Drag Badge in Direct Touch Mode
            if !hideOverlayChrome && dragButtonHeld && !usesTrackpad && !store.tabletTouchMode && !store.precisionPointerMode && bridge.isConnected && bridge.hasFirstVideoFrame {
                VStack {
                    HStack(spacing: 5) {
                        Circle()
                            .fill(RemotePalette.primaryBlue)
                            .frame(width: 6, height: 6)
                        Text("拖拽中")
                            .font(.system(size: 11, weight: .semibold))
                            .foregroundStyle(.white)
                    }
                    .padding(.horizontal, 10)
                    .padding(.vertical, 4.5)
                    .background(Color.black.opacity(0.68), in: Capsule())
                    .overlay(Capsule().strokeBorder(RemotePalette.primaryBlue.opacity(0.65), lineWidth: 0.8))
                    .padding(.top, safeInsets.top + 12)
                    Spacer()
                }
                .allowsHitTesting(false)
                .transition(.opacity)
            }

            // Top-Center Fullscreen Window Guide Capsule (cancelable, visible across all modes)
            if !hideOverlayChrome && store.fullscreenWindowGuideActive && bridge.isConnected && !store.viewOnly {
                VStack {
                    HStack(spacing: 8) {
                        Image(systemName: "arrow.up.left.and.arrow.down.right")
                            .font(.system(size: 11, weight: .semibold))
                            .foregroundStyle(RemotePalette.primaryBlue)
                        Text("点击目标窗口即可全屏 / 还原")
                            .font(.system(size: 12, weight: .semibold))
                            .foregroundStyle(.white)
                        Button {
                            store.fullscreenWindowGuideActive = false
                        } label: {
                            Text("取消")
                                .font(.system(size: 11, weight: .semibold))
                                .foregroundStyle(.white.opacity(0.88))
                                .padding(.horizontal, 8)
                                .padding(.vertical, 3)
                                .background(Color.white.opacity(0.16), in: Capsule())
                        }
                        .buttonStyle(.plain)
                    }
                    .padding(.horizontal, 12)
                    .padding(.vertical, 6)
                    .remoteFlatSurface(in: Capsule(), fill: RemotePalette.drawerBg.opacity(0.92))
                    .overlay(Capsule().strokeBorder(RemotePalette.primaryBlue.opacity(0.55), lineWidth: 0.8))
                    .padding(.top, safeInsets.top + 10)
                    Spacer()
                }
                .transition(.move(edge: .top).combined(with: .opacity))
            }
                }
                .onChange(of: shellSize) { newSize in
                    let actualLand = newSize.width > newSize.height
                    if store.isLandscape != actualLand {
                        store.isLandscape = actualLand
                    }
                    let nextOrient = Self.currentInterfaceOrientation()
                    if nextOrient != .unknown && interfaceOrientation != nextOrient {
                        interfaceOrientation = nextOrient
                    }
                }
                .onReceive(NotificationCenter.default.publisher(for: UIDevice.orientationDidChangeNotification)) { _ in
                    let syncOrientation = {
                        let nextOrient = Self.currentInterfaceOrientation()
                        if nextOrient != .unknown && interfaceOrientation != nextOrient {
                            interfaceOrientation = nextOrient
                        }
                    }
                    syncOrientation()
                    DispatchQueue.main.async { syncOrientation() }
                    DispatchQueue.main.asyncAfter(deadline: .now() + 0.18) { syncOrientation() }
                    DispatchQueue.main.asyncAfter(deadline: .now() + 0.38) { syncOrientation() }
                }
            }
            .ignoresSafeArea(.container)
            .ignoresSafeArea(.keyboard, edges: store.showKeyboard ? .bottom : [])
            .onChange(of: wantsSystemPointerLock) { shouldLock in
                QlinkPointerLockManager.setLocked(shouldLock)
                updateExternalMouseRuntimeDetail()
                syncHostCursorVisibility()
            }
            .onChange(of: pointerLockManager.isSystemLocked) { locked in
                if locked && store.externalMouseMode == .gameRelativeLocked {
                    store.activePointerSource = .hardwareRelativeLocked
                } else if !locked && store.activePointerSource == .hardwareRelativeLocked {
                    store.activePointerSource = .touchVirtual
                }
                updateExternalMouseRuntimeDetail()
                syncHostCursorVisibility()
            }
            .onChange(of: store.externalMouseMode) { mode in
                if mode == .disabled && store.activePointerSource != .touchVirtual {
                    store.activePointerSource = .touchVirtual
                }
                releasePhysicalInputs()
                QlinkPointerLockManager.setLocked(wantsSystemPointerLock)
                updateExternalMouseRuntimeDetail()
                syncHostCursorVisibility()
            }
            .onChange(of: store.activePointerSource) { _ in
                syncHostCursorVisibility()
            }

            // Proactive Centered Frosted Liquid-Glass Remote Host Update Prompt (never overlaps drawer)
            if let promptInfo = store.hostUpdatePromptInfo, !store.hostUpdateActive, !store.isExiting {
                proactiveHostUpdateModal(info: promptInfo)
                    .transition(.opacity.combined(with: .scale(scale: 0.96)))
                    .zIndex(92)
            }

            // Pure-black Remote Host Update overlay rendered topmost above all floating controls/HUD/bars
            if !store.isExiting && store.hostUpdateActive {
                IOSBlackHostUpdateOverlay(
                    statusText: store.hostUpdateStatusText,
                    progress: store.hostUpdateProgress,
                    stageIndex: store.hostUpdateStageIndex,
                    failed: store.hostUpdateFailed,
                    onDismiss: { store.dismissRemoteHostUpdate() },
                    onExit: {
                        store.dismissRemoteHostUpdate()
                        performExit()
                    }
                )
                .opacity(store.isExiting ? 0 : 1)
                .transition(.identity)
                .zIndex(94)
            }

            // UU-Style Frosted Glass Face ID Modals (Service Guide / Save Password Card — dimmed backdrop, never overlaps drawer)
            if effectiveFaceIdUnlockPhase == .serviceGuide, !store.isExiting {
                faceIdServiceGuideModal
                    .transition(.opacity.combined(with: .scale(scale: 0.96)))
                    .zIndex(93)
            } else if effectiveFaceIdUnlockPhase == .savePassword, !store.isExiting {
                faceIdSavePasswordModal
                    .transition(.opacity.combined(with: .scale(scale: 0.96)))
                    .zIndex(93)
            }

            // Immersive Keymap Editor (handles its own safe area)
            if store.showKeymapEditor {
                IOSKeymapEditorView(keymapStore: keymapStore) {
                    store.showKeymapEditor = false
                }
            }

            // 3-Step Onboarding Guide
            if store.showGuideOverlay {
                IOSOnboardingGuideOverlay(step: $store.guideStep) {
                    store.showGuideOverlay = false
                }
            }

            // Horizontal push-stack overlays for in-session tools (replaces .fullScreenCover so
            // right-swipe back slides horizontally with zero conflicting top-to-bottom UIKit drop).
            if store.showFileTransferModal {
                IOSLightFileTransferSheet(
                    deviceName: targetName,
                    hubWsUrl: hubWsUrl,
                    targetId: targetId,
                    forceRelay: store.forceRelayBoost,
                    bridge: bridge,
                    onDismiss: {
                        withAnimation(.spring(response: 0.30, dampingFraction: 0.88)) {
                            store.showFileTransferModal = false
                        }
                    }
                )
                .edgeSwipeBack { store.showFileTransferModal = false }
                .transition(.move(edge: .trailing))
                .zIndex(95)
            }

            if store.showTerminalModal {
                IOSRemoteTerminalSheet(
                    hubWsUrl: hubWsUrl,
                    targetId: targetId,
                    forceRelay: store.forceRelayBoost,
                    bridge: bridge,
                    onDismiss: {
                        withAnimation(.spring(response: 0.30, dampingFraction: 0.88)) {
                            store.showTerminalModal = false
                        }
                    }
                )
                .edgeSwipeBack {
                    // The sheet cancels only its own PTY owner/ticket on disappearance.
                    store.showTerminalModal = false
                }
                .transition(.move(edge: .trailing))
                .zIndex(96)
            }

            if store.showPortForwardModal {
                IOSPortForwardSheet(
                    hubWsUrl: hubWsUrl,
                    targetId: targetId,
                    forceRelay: store.forceRelayBoost,
                    bridge: bridge,
                    onDismiss: {
                        withAnimation(.spring(response: 0.30, dampingFraction: 0.88)) {
                            store.showPortForwardModal = false
                        }
                    }
                )
                .edgeSwipeBack { store.showPortForwardModal = false }
                .transition(.move(edge: .trailing))
                .zIndex(97)
            }

            // Transient Toast (top-center floating pill above modals at zIndex 98, never covering drawer toggles)
            if let toast = store.inlineToast {
                let winSafe = Self.currentWindowSafeInsets()
                let toastSafeTop = hasMeasuredSafeInsets ? measuredSafeInsets.top : winSafe.top
                let toastSafeTrail = hasMeasuredSafeInsets ? measuredSafeInsets.trailing : winSafe.right
                let isPad = QlinkOrientationManager.isPad
                let toastLandscape = stageSize.width > stageSize.height
                let screenLong = max(stageSize.width, stageSize.height)
                let toastDrawerW: CGFloat = isPad
                    ? min(392, max(348, stageSize.width * 0.32))
                    : min(336, max(308, screenLong * 0.39))
                VStack {
                    Text(toast)
                        .font(.system(size: 11.5, weight: .medium))
                        .foregroundStyle(.white)
                        .multilineTextAlignment(.center)
                        .padding(.horizontal, 13)
                        .padding(.vertical, 7)
                        .remoteFlatSurface(in: Capsule(), fill: RemotePalette.drawerBg.opacity(0.94))
                        .overlay(Capsule().strokeBorder(Color.white.opacity(0.14), lineWidth: 0.6))
                        .shadow(color: Color.black.opacity(0.32), radius: 10, y: 3)
                        .padding(.top, toastSafeTop + (store.fullscreenWindowGuideActive ? 48 : 8))
                        .padding(.horizontal, 20)
                        .padding(
                            .trailing,
                            (toastLandscape && store.showDrawer)
                                ? (toastSafeTrail + toastDrawerW + ((!store.toolbarCollapsed && !store.viewOnly) ? 62 : 12))
                                : 0
                        )
                    Spacer()
                }
                .ignoresSafeArea(.container)
                .allowsHitTesting(false)
                .zIndex(98)
            }
        }
        .alert("需要远程协助验证码", isPresented: assistPromptBinding, presenting: presentedAssistChallenge) { receipt in
            TextField("输入被控电脑 6 位验证码", text: Binding(
                get: { presentedAssistChallenge == receipt ? assistCodeDraft : "" },
                set: { if presentedAssistChallenge == receipt { assistCodeDraft = $0 } }
            ))
            .keyboardType(.asciiCapable)
            Button("连接验证") {
                submitPresentedAssistCode(receipt)
            }
            Button("退出远控", role: .cancel) {
                // A stale alert must not exit another target or a newer challenge.
                guard presentedAssistChallenge == receipt, bridge.assistChallengeReceipt == receipt else {
                    representCurrentAssistPrompt()
                    return
                }
                assistCodeDraft = ""
                performExit()
            }
        } message: { receipt in
            Text(bridge.assistChallengeReceipt == receipt
                 ? (bridge.authRejectedMessage ?? "被控电脑已开启协助验证码保护，请输入验证码完成加密鉴权。")
                 : "协助验证已变化，请重新输入。")
        }
        .onChange(of: bridge.assistChallengeReceipt) { receipt in
            captureAssistPrompt(receipt)
        }
        // Strictly NEVER attach `.edgeSwipeBack` onto IOSRemoteWorkspaceShell (it hijacks the entire
        // 24pt leading edge of the remote canvas!). Defer iOS system edge gestures & dim Home Indicator.
        .defersSystemGestures(on: .all)
        .persistentSystemOverlays(.hidden)
        .onReceive(NotificationCenter.default.publisher(for: UIResponder.keyboardWillChangeFrameNotification)) { note in
            guard let endFrame = note.userInfo?[UIResponder.keyboardFrameEndUserInfoKey] as? CGRect else { return }
            keyboardScreenFrame = endFrame
            updateKeyboardViewportPan()
        }
        .onReceive(NotificationCenter.default.publisher(for: UIResponder.keyboardDidChangeFrameNotification)) { note in
            guard let endFrame = note.userInfo?[UIResponder.keyboardFrameEndUserInfoKey] as? CGRect else { return }
            keyboardScreenFrame = endFrame
            updateKeyboardViewportPan()
        }
        .onReceive(NotificationCenter.default.publisher(for: UIResponder.keyboardWillHideNotification)) { _ in
            keyboardScreenFrame = .null
            updateKeyboardViewportPan()
        }
        .onChange(of: store.showKeyboard) { shown in
            keyboardAnchorY = shown ? cursorModel.norm.y : nil
            if !shown {
                customKeyboardHeight = 0
            }
            updateKeyboardViewportPan()
        }
        .alert("退出远程控制？", isPresented: $showExitConfirm) {
            Button("继续远控", role: .cancel) { showExitConfirm = false }
            Button("确认退出", role: .destructive) {
                showExitConfirm = false
                performExit()
            }
        } message: {
            Text("确认断开与「\(targetName)」的远程桌面连接？")
        }
        .alert("未开启麦克风权限", isPresented: $showMicPermissionAlert) {
            Button("前往系统设置") {
                SystemPermissionsManager.openAppSettings()
            }
            Button("取消", role: .cancel) {}
        } message: {
            Text("需要麦克风权限才能将您的语音实时传至被控电脑。请前往系统设置开启 Qlink 的麦克风访问权限。")
        }
        .onAppear {
            handleShellAppear()
        }
    }

    private func applyHardwareAndConnectionModifiers<Content: View>(_ content: Content) -> some View {
        content
            .onReceive(NotificationCenter.default.publisher(for: .GCControllerDidConnect)) { _ in setupHardwarePeripherals() }
            .onReceive(NotificationCenter.default.publisher(for: .GCControllerDidDisconnect)) { _ in setupHardwarePeripherals() }
            .onReceive(NotificationCenter.default.publisher(for: .GCKeyboardDidConnect)) { _ in setupHardwarePeripherals() }
            .onReceive(NotificationCenter.default.publisher(for: .GCKeyboardDidDisconnect)) { _ in
                releasePhysicalInputs()
                teardownKeyboardHandlers()
                setupHardwarePeripherals()
            }
            .onReceive(NotificationCenter.default.publisher(for: .GCMouseDidConnect)) { _ in
                setupHardwarePeripherals()
                syncHostCursorVisibility()
            }
            .onReceive(NotificationCenter.default.publisher(for: .GCMouseDidBecomeCurrent)) { _ in
                setupHardwarePeripherals()
                syncHostCursorVisibility()
            }
            .onReceive(NotificationCenter.default.publisher(for: .GCMouseDidStopBeingCurrent)) { _ in
                releasePhysicalInputs()
                teardownMouseHandlers()
                setupHardwarePeripherals()
                syncHostCursorVisibility()
            }
            .onReceive(NotificationCenter.default.publisher(for: .GCMouseDidDisconnect)) { _ in
                releasePhysicalInputs()
                teardownMouseHandlers()
                setupHardwarePeripherals()
                syncHostCursorVisibility()
            }
            .onChange(of: bridge.isConnected) { connected in
                handleBridgeConnectedChange(connected)
            }
            .onChange(of: firstFrameStallReason) { reason in
                if reason != nil && store.backgroundSuspendState == .autoResuming {
                    resumeWatchdogTask?.cancel()
                    resumeWatchdogTask = nil
                    store.backgroundSuspendState = .active
                }
            }
            .onChange(of: bridge.cursorShapeId) { shape in
                if shape == 1 {
                    if !usesTrackpad && Date().timeIntervalSince(touchScratch.lastTapAtDate) <= 1.2 {
                        maybeShowTextFieldPill()
                    }
                } else if showTextFieldInputPill {
                    textFieldPillTask?.cancel()
                    withAnimation(.easeOut(duration: 0.18)) {
                        showTextFieldInputPill = false
                    }
                }
            }
            .onChange(of: bridge.hostSessionLocked) { locked in
                handleHostSessionLockedChange(locked)
            }
            .onChange(of: bridge.lastAutoUnlockFeedback?.id) { _ in
                handleAutoUnlockFeedback(bridge.lastAutoUnlockFeedback)
            }
            .onChange(of: bridge.authChallengeRequired) { needed in
                if needed && store.backgroundSuspendState == .autoResuming {
                    resumeWatchdogTask?.cancel()
                    resumeWatchdogTask = nil
                    store.backgroundSuspendState = .active
                } else if !needed && bridge.isConnected && bridge.assistChallengeReceipt == nil {
                    syncHostSettingsIfConnected()
                }
            }
            .onReceive(bridge.telemetryStore.$hostResolutionReceipt) { _ in
                // @Published emits before storage is assigned; read the complete snapshot next turn.
                Task { @MainActor in store.reconcileSuperResConfirmation(bridge: bridge) }
            }
            .onReceive(bridge.telemetryStore.$telemetry) { _ in
                if !hudTelemetryReady && bridge.lastTelemetryAt != .distantPast {
                    hudTelemetryReady = true
                    hudTelemetryFallbackTask?.cancel()
                    hudTelemetryFallbackTask = nil
                }
                store.reconcileSuperResConfirmation(bridge: bridge)
            }
    }

    private func applyHostAndSessionModifiers<Content: View>(_ content: Content) -> some View {
        content
            .onChange(of: bridge.hostStatusMessageSeq) { _ in
                store.handleHostStatusMessage(bridge.lastHostStatusMessage, bridge: bridge)
            }
            .onChange(of: store.hostUpdateActive) { active in
                if active {
                    store.showDrawer = false
                    drawerExpanded = false
                    store.showKeyboard = false
                    store.showFloatingHandwriting = false
                    store.showKeymapEditor = false
                    store.showGuideOverlay = false
                    store.showFileTransferModal = false
                    store.showTerminalModal = false
                    store.showPortForwardModal = false
                    store.annotateMode = false
                    store.hostUpdatePromptInfo = nil
                    interruptRemoteInput()
                }
            }
            .onChange(of: targetId) { _ in
                firstFrameStallReason = nil
                firstFrameAutoFallbackTried = false
            }
            .onChange(of: bridge.hasFirstVideoFrame) { ready in
                handleFirstVideoFrameChange(ready)
                store.reconcileSuperResConfirmation(bridge: bridge)
            }
            .onChange(of: bridge.displays) { _ in
                store.reconcileSuperResConfirmation(bridge: bridge)
            }
            .onChange(of: bridge.activeDisplayIndex) { _ in
                store.reconcileSuperResConfirmation(bridge: bridge)
            }
            .onChange(of: store.bgAutoPipEnabled) { enabled in
                if bridge.hasFirstVideoFrame {
                    if enabled {
                        ensurePipCallbacks()
                        videoController.allowBackgroundDecode = true
                    }
                    pipManager.setAutoStartOnBackground(enabled, displayLayer: videoController.displayLayer)
                }
            }
            .onChange(of: bridge.hostAppVersion) { _ in
                triggerPostReconnectHostUpdateVerificationIfReady()
            }
            .onChange(of: bridge.lastUpdateResult) { _ in
                triggerPostReconnectHostUpdateVerificationIfReady()
            }
            .onChange(of: bridge.captureBlockedReason) { _ in
                if isCaptureBlockedByWinlogonService && store.backgroundSuspendState == .autoResuming {
                    resumeWatchdogTask?.cancel()
                    resumeWatchdogTask = nil
                    store.backgroundSuspendState = .active
                }
                triggerPostReconnectHostUpdateVerificationIfReady()
            }
            .task(id: "\(targetId)|\(bridge.isConnected ? 1 : 0)|\(bridge.hasFirstVideoFrame ? 1 : 0)") {
                await runProactiveHostUpdateCheck()
            }
            .task(id: "\(targetId)|\(store.hostUpdateAwaitingReconnect)") {
                await runHostUpdateReconnectLoop()
            }
            .onChange(of: zoomScale) { z in
                edgePanDriver.syncExternalPan(panOffset, zoom: z)
                if store.showKeyboard || imeKeyboardHeight > 16 {
                    updateKeyboardViewportPan()
                } else {
                    clampKeyboardShift()
                }
                if z > 1.03 {
                    zoomPillDimmed = false
                    zoomPillIdleTick &+= 1
                } else {
                    zoomPillDimmed = false
                }
            }
            .onChange(of: liveAspect) { _ in
                if store.showKeyboard || imeKeyboardHeight > 16 { updateKeyboardViewportPan() }
            }
            .onChange(of: panOffset) { p in
                if !edgePanDriver.isDriving {
                    edgePanDriver.syncExternalPan(p, zoom: zoomScale)
                }
                clampKeyboardShift()
                if zoomScale > 1.03 {
                    zoomPillDimmed = false
                    zoomPillIdleTick &+= 1
                }
            }
            .task(id: "\(zoomScale > 1.03 ? 1 : 0)|\(zoomPillIdleTick)") {
                guard zoomScale > 1.03 else { return }
                try? await Task.sleep(nanoseconds: 2_000_000_000)
                guard !Task.isCancelled, zoomScale > 1.03 else { return }
                withAnimation(.easeOut(duration: 0.35)) {
                    zoomPillDimmed = true
                }
            }
            .onChange(of: pipManager.isActive) { active in
                if active {
                    bgKeepAlive.stop(deactivateSession: false)
                    bridge.setVideoPaused(false)
                }
            }
            .onChange(of: scenePhase) { phase in
                handleScenePhaseChange(phase)
            }
    }

    private func applyInputAndLifecycleModifiers<Content: View>(_ content: Content) -> some View {
        content
            .onChange(of: store.showTerminalModal || store.showFileTransferModal || store.showPortForwardModal ||
                      store.showGuideOverlay || bridge.authChallengeRequired || store.hostUpdatePromptInfo != nil || store.hostUpdateActive) { blocked in
                if blocked { interruptRemoteInput() }
            }
            .onChange(of: store.annotateMode) { _ in interruptRemoteInput() }
            .onChange(of: store.showKeymapEditor) { _ in interruptRemoteInput() }
            .onChange(of: store.viewOnly) { vo in
                if vo {
                    interruptRemoteInput()
                    store.precisionPointerMode = false
                    store.showKeyboard = false
                    store.showFloatingHandwriting = false
                    store.micActive = false
                    bridge.setMicCaptureEnabled(false)
                } else if store.micActive && bridge.isConnected {
                    bridge.setMicCaptureEnabled(true)
                }
                syncHostCursorVisibility()
            }
            .onChange(of: store.inputMode) { mode in
                interruptRemoteInput()
                if mode != .touch {
                    store.precisionPointerMode = false
                    store.tabletTouchMode = false
                }
                syncHostCursorVisibility()
            }
            .onChange(of: store.tabletTouchMode) { tablet in
                interruptRemoteInput()
                if tablet {
                    store.precisionPointerMode = false
                    if store.inputMode != .touch {
                        store.inputMode = .touch
                    }
                }
                syncHostCursorVisibility()
            }
            .onChange(of: store.virtualMouseInTouch) { _ in
                syncHostCursorVisibility()
            }
            .onChange(of: store.precisionPointerMode) { enabled in
                interruptRemoteInput()
                if enabled {
                    store.tabletTouchMode = false
                    if store.inputMode != .touch {
                        store.inputMode = .touch
                    }
                }
                syncHostCursorVisibility()
            }
            .onChange(of: store.keymapEnabled) { _ in
                interruptRemoteInput()
                syncHostCursorVisibility()
            }
            .onChange(of: keymapStore.activeProfileId) { _ in
                interruptRemoteInput()
                syncHostCursorVisibility()
            }
            .onChange(of: keymapStore.activeProfile.camera3D.enabled) { _ in
                interruptRemoteInput()
                syncHostCursorVisibility()
            }
            .onChange(of: store.connectedMouseName) { _ in
                interruptRemoteInput()
                updateExternalMouseRuntimeDetail()
                syncHostCursorVisibility()
            }
            .onChange(of: bridge.activeDisplayIndex) { _ in
                interruptRemoteInput()
                store.precisionPointerMode = false
            }
            .onChange(of: store.showDrawer) { shown in
                if shown { interruptRemoteInput() }
            }
            .onChange(of: store.showKeyboard) { shown in
                if shown { interruptRemoteInput() }
            }
            .onChange(of: imeKeyboardHeight > 24) { active in
                if active { interruptRemoteInput() }
            }
            .onChange(of: store.isPipMode) { active in
                if active { interruptRemoteInput() }
            }
            .onChange(of: store.isExiting) { exiting in
                if exiting { store.precisionPointerMode = false }
            }
            .task(id: "\(store.autoHideToolbar.rawValue)|\(store.isLandscape)|\(store.toolbarCollapsed)|\(store.showDrawer)|\(store.showKeyboard)|\(lastUiInteractionTick)") {
                await runToolbarAutoHideTask()
            }
            .task(id: "\(bridge.isConnected)|\(bridge.hasFirstVideoFrame)") {
                await runFirstFrameWatchdogTask()
            }
            .onReceive(NotificationCenter.default.publisher(for: UIPasteboard.changedNotification)) { _ in
                if store.clipboardSyncEnabled && scenePhase == .active {
                    syncLocalClipboardToHostIfNeeded(forceFromForeground: false)
                }
            }
            .onDisappear {
                handleShellDisappear()
            }
            .onChange(of: store.isLandscape) { _ in
                drawerExpanded = false
                drawerDragOffset = 0
            }
            .background(Color.black.ignoresSafeArea())
            .preferredColorScheme(store.showFileTransferModal ? .light : .dark)
            .statusBarHidden(!store.showFileTransferModal)
            // Keep the stage and orientation fixed while the IME is appearing. Only the
            // input dock moves with the measured keyboard overlap.
            .ignoresSafeArea(.keyboard, edges: store.showKeyboard ? .bottom : [])
    }

    private var assistPromptBinding: Binding<Bool> {
        let receipt = presentedAssistChallenge
        return Binding(
            get: {
                guard let receipt else { return false }
                return bridge.authChallengeRequired && !store.isExiting && bridge.assistChallengeReceipt == receipt
            },
            set: { shown in
                // SwiftUI may dismiss an old alert after a newer challenge arrived.
                if !shown, let receipt, bridge.assistChallengeReceipt == receipt {
                    bridge.authChallengeRequired = false
                }
            }
        )
    }

    private func captureAssistPrompt(_ receipt: AssistChallengeReceipt?) {
        guard presentedAssistChallenge != receipt else { return }
        let replacing = presentedAssistChallenge != nil && receipt != nil
        presentedAssistChallenge = receipt
        assistCodeDraft = ""
        if replacing && bridge.authChallengeRequired {
            representCurrentAssistPrompt()
        }
    }

    private func representCurrentAssistPrompt() {
        guard let current = bridge.assistChallengeReceipt, !store.isExiting else { return }
        // Keep the bridge's presentation Bool authoritative but reopen only the exact current receipt.
        bridge.authChallengeRequired = false
        DispatchQueue.main.async {
            guard !store.isExiting, bridge.assistChallengeReceipt == current else { return }
            if presentedAssistChallenge != current {
                presentedAssistChallenge = current
                assistCodeDraft = ""
            }
            bridge.authChallengeRequired = true
        }
    }

    private func submitPresentedAssistCode(_ receipt: AssistChallengeReceipt) {
        guard presentedAssistChallenge == receipt, bridge.assistChallengeReceipt == receipt else {
            representCurrentAssistPrompt()
            return
        }
        let submitted = bridge.submitAssistCode(assistCodeDraft, challenge: receipt)
        assistCodeDraft = ""
        if !submitted {
            store.showTransientToast("验证码未发送，请重试")
            representCurrentAssistPrompt()
        }
    }

    private func handleShellAppear() {
        captureAssistPrompt(bridge.assistChallengeReceipt)
        // Never carry stale `micActive = true` across remote sessions!
        store.micActive = false
        bridge.setMicCaptureEnabled(false)
        store.backgroundSuspendState = .active
        store.faceIdUnlockPhase = .hidden
        store.faceIdUnlockErrorHint = nil
        hudTelemetryReady = (bridge.lastTelemetryAt != .distantPast)
        if !store.hostUpdateActive {
            store.hostUpdateCheckDoneForSession = false
            store.hostUpdatePromptInfo = nil
        }
        let actualLand = QlinkOrientationManager.isCurrentWindowLandscape()
        if store.isLandscape != actualLand {
            store.isLandscape = actualLand
        }
        interfaceOrientation = Self.currentInterfaceOrientation()
        liveAspect = videoController.videoAspect
        if bridge.hasFirstVideoFrame { orientForFirstPicture() }
        videoController.onVideoAspectChanged = { aspect in
            liveAspect = aspect
        }
        setupHardwarePeripherals()
        syncHostSettingsIfConnected()
        if bridge.isConnected && !store.isAssistSession {
            RemoteSessionStore.saveLastActiveSession(deviceId: targetId, name: targetName)
        }
        if bridge.hasFirstVideoFrame {
            if store.sessionFirstFrameAt == nil {
                store.sessionFirstFrameAt = Date()
            }
            if store.bgAutoPipEnabled {
                ensurePipCallbacks()
                videoController.allowBackgroundDecode = true
                pipManager.setAutoStartOnBackground(true, displayLayer: videoController.displayLayer)
            }
        }
        lastPasteboardChangeCount = UIPasteboard.general.changeCount
        bridge.onRemoteClipboard = { text in
            // Host -> iOS clipboard writes ALWAYS remain enabled (writing never triggers iOS privacy banners!).
            let normalized = IOSClipboardHistoryStore.normalize(text)
            guard !normalized.isEmpty else { return }
            lastLocalClipboard = normalized
            UIPasteboard.general.string = normalized
            lastPasteboardChangeCount = UIPasteboard.general.changeCount
            store.clipboardHistory.record(normalized)
        }
        bridge.onMicCaptureStateChanged = { active, errMsg in
            if !active && store.micActive {
                store.micActive = false
            }
            if let errMsg, !errMsg.isEmpty, !showMicPermissionAlert {
                store.showTransientToast(errMsg)
            }
        }
        bridge.onMicPermissionDenied = {
            store.micActive = false
            showMicPermissionAlert = true
        }
        bridge.onGamepadRumble = { _, large, small in
            if store.gamepadRumbleHaptic && (large > 20 || small > 20) {
                UIImpactFeedbackGenerator(style: large > 140 ? .heavy : .medium).impactOccurred()
            }
        }
    }

    private func handleBridgeConnectedChange(_ connected: Bool) {
        if connected {
            syncHostSettingsIfConnected()
            if !store.isAssistSession {
                RemoteSessionStore.saveLastActiveSession(deviceId: targetId, name: targetName)
            }
            if bridge.lastTelemetryAt != .distantPast {
                hudTelemetryReady = true
            }
        } else {
            firstFrameStallReason = nil
            connectHapticPlayed = false
            hudTelemetryReady = false
            hudTelemetryFallbackTask?.cancel()
            hudTelemetryFallbackTask = nil
            store.sessionFirstFrameAt = nil
            faceIdUnlockWatchdogTask?.cancel()
            faceIdUnlockWatchdogTask = nil
            store.faceIdUnlockPhase = .hidden
            store.faceIdUnlockErrorHint = nil
            store.hostUpdatePromptInfo = nil
            store.micActive = false
            bridge.setMicCaptureEnabled(false)
            store.showKeyboard = false
            store.showFloatingHandwriting = false
            interruptRemoteInput()
            store.precisionPointerMode = false
            if store.hostUpdateActive && store.hostUpdateAwaitingReconnect {
                store.hostUpdateSawDisconnect = true
                store.hostUpdateStageIndex = 4
                store.hostUpdateStatusText = "被控端安装重启中，正在自动重连..."
            }
        }
    }

    private func handleHostSessionLockedChange(_ locked: Bool) {
        if !locked {
            let wasUnlocking = (store.faceIdUnlockPhase == .unlocking || store.faceIdUnlockPhase == .authenticating)
            faceIdUnlockWatchdogTask?.cancel()
            faceIdUnlockWatchdogTask = nil
            if wasUnlocking {
                store.triggerHapticSuccess()
            }
            withAnimation(.easeOut(duration: 0.2)) {
                store.faceIdUnlockPhase = .hidden
                store.faceIdUnlockErrorHint = nil
            }
        } else {
            if store.showKeyboard || imeKeyboardHeight > 16 {
                updateKeyboardViewportPan()
            }
        }
    }

    private func orientForFirstPicture() {
        guard !orientationChosen, !store.isExiting else { return }
        orientationChosen = true
        guard !store.hostUpdateActive, !store.hostUpdateAwaitingReconnect,
              store.sessionSnapshot == nil, store.backgroundSuspendState == .active,
              !store.isPipMode, !store.showKeyboard else { return }
        QlinkOrientationManager.orientForDesktop(aspect: videoController.videoAspect) { settledLand in
            if store.isLandscape != settledLand {
                store.isLandscape = settledLand
            }
            let nextOrient = Self.currentInterfaceOrientation()
            if nextOrient != .unknown && interfaceOrientation != nextOrient {
                interfaceOrientation = nextOrient
            }
        }
    }

    private func handleFirstVideoFrameChange(_ ready: Bool) {
        if ready {
            orientForFirstPicture()
            firstFrameStallReason = nil
            firstFrameAutoFallbackTried = false
            syncHostCursorVisibility()
        }
        if ready && !connectHapticPlayed {
            connectHapticPlayed = true
            store.triggerHapticSuccess()
        }
        if ready {
            if store.sessionFirstFrameAt == nil {
                store.sessionFirstFrameAt = Date()
            }
            if !store.isAssistSession {
                RemoteSessionStore.saveLastActiveSession(deviceId: targetId, name: targetName)
            }
            if bridge.lastTelemetryAt != .distantPast {
                hudTelemetryReady = true
            } else {
                hudTelemetryFallbackTask?.cancel()
                hudTelemetryFallbackTask = Task { @MainActor in
                    try? await Task.sleep(nanoseconds: 1_600_000_000)
                    guard !Task.isCancelled, bridge.hasFirstVideoFrame else { return }
                    hudTelemetryReady = true
                }
            }
            if store.bgAutoPipEnabled {
                ensurePipCallbacks()
                videoController.allowBackgroundDecode = true
                pipManager.setAutoStartOnBackground(true, displayLayer: videoController.displayLayer)
            }
            if store.backgroundSuspendState == .autoResuming {
                resumeWatchdogTask?.cancel()
                resumeWatchdogTask = nil
                if let snap = store.sessionSnapshot {
                    store.inputMode = snap.inputMode
                    if !QlinkOrientationManager.isPad && snap.isLandscape != QlinkOrientationManager.isCurrentWindowLandscape() {
                        QlinkOrientationManager.setLandscape(snap.isLandscape) { settledLand in
                            if store.isLandscape != settledLand {
                                store.isLandscape = settledLand
                            }
                        }
                    }
                    if snap.zoomScale > 1.01 {
                        zoomScale = min(5.0, snap.zoomScale)
                    }
                }
                store.sessionSnapshot = nil
                withAnimation(.easeOut(duration: 0.2)) {
                    store.backgroundSuspendState = .active
                }
            } else if (store.hostUpdateActive || store.hostUpdateAwaitingReconnect)
                        && !QlinkOrientationManager.isPad
                        && store.isLandscape
                        && !QlinkOrientationManager.isCurrentWindowLandscape() {
                QlinkOrientationManager.setLandscape(true) { settledLand in
                    if store.isLandscape != settledLand {
                        store.isLandscape = settledLand
                    }
                }
            }
            triggerPostReconnectHostUpdateVerificationIfReady()
        } else {
            store.sessionFirstFrameAt = nil
        }
    }

    @MainActor
    private func runProactiveHostUpdateCheck() async {
        guard bridge.isConnected,
              bridge.hasFirstVideoFrame,
              !store.isExiting,
              !store.hostUpdateActive,
              !store.hostUpdateCheckDoneForSession,
              !bridge.authChallengeRequired,
              !store.viewOnly,
              !isCaptureBlockedByWinlogonService else { return }
        try? await Task.sleep(nanoseconds: 1_200_000_000)
        guard !Task.isCancelled,
              bridge.isConnected,
              bridge.hasFirstVideoFrame,
              !store.isExiting,
              !store.hostUpdateActive,
              !store.hostUpdateCheckDoneForSession,
              !isCaptureBlockedByWinlogonService else { return }
        store.hostUpdateCheckDoneForSession = true
        guard let latest = await AppUpdater.fetchLatestWindowsHostUpdate() else { return }
        guard !Task.isCancelled,
              bridge.isConnected,
              !store.isExiting,
              !store.hostUpdateActive else { return }
        let rawPlatform = bridge.hostOsPlatform.trimmingCharacters(in: .whitespacesAndNewlines)
        let effectiveOs = (rawPlatform.isEmpty ? targetOsName : rawPlatform)
            .trimmingCharacters(in: .whitespacesAndNewlines)
            .lowercased()
        let isWindowsHost = effectiveOs.isEmpty || effectiveOs.contains("win")
        guard isWindowsHost else { return }
        let remoteVer = bridge.hostAppVersion.trimmingCharacters(in: .whitespacesAndNewlines)
        let effectiveRemoteVer = remoteVer.isEmpty ? "2.3.0" : remoteVer
        guard AppUpdater.compareVersions(effectiveRemoteVer, latest.version) == .orderedAscending,
              !store.isHostUpdateDismissed(deviceId: targetId, version: latest.version) else {
            return
        }
        withAnimation(.spring(response: 0.30, dampingFraction: 0.86)) {
            store.showDrawer = false
            drawerExpanded = false
            store.hostUpdatePromptInfo = latest
        }
    }

    @MainActor
    private func runHostUpdateReconnectLoop() async {
        guard store.hostUpdateActive && store.hostUpdateAwaitingReconnect else { return }
        let deadline = ProcessInfo.processInfo.systemUptime + 120
        while !Task.isCancelled && store.hostUpdateActive && store.hostUpdateAwaitingReconnect {
            try? await Task.sleep(nanoseconds: 3_500_000_000)
            guard !Task.isCancelled && store.hostUpdateActive && store.hostUpdateAwaitingReconnect else { return }

            if bridge.isConnected {
                triggerPostReconnectHostUpdateVerificationIfReady()
            }
            guard store.hostUpdateActive && store.hostUpdateAwaitingReconnect else { return }

            if ProcessInfo.processInfo.systemUptime >= deadline {
                store.hostUpdateFailed = true
                store.hostUpdateAwaitingReconnect = false
                store.hostUpdateStatusText = bridge.isConnected
                    ? "尚未核验更新完成，请检查被控端版本"
                    : "等待被控端重启超时，请检查被控电脑状态"
                return
            }
            if !bridge.isConnected {
                store.hostUpdateSawDisconnect = true
                store.hostUpdateStageIndex = 4
                store.hostUpdateStatusText = "等待被控端重启完成，正在自动重连..."
                // The transport owns its retry budget and backoff; don't reset a live attempt.
                if !bridge.connectionAttemptActive {
                    onToggleRelayReconnect(store.forceRelayBoost)
                }
            }
        }
    }

    private func handleScenePhaseChange(_ phase: ScenePhase) {
        if phase != .active {
            interruptRemoteInput()
        }
        if phase == .background {
            guard !store.isExiting else { return }
            if store.backgroundSuspendState == .zeroPowerSuspended {
                bgKeepAlive.stop(deactivateSession: true)
                return
            }
            let willStartWarmKeepAlive = bridge.isConnected && !store.isPipMode && !pipManager.isActive
            if !store.isPipMode && !pipManager.isActive && (store.micActive || bridge.isMicCaptureActive) {
                store.micActive = false
                bridge.setMicCaptureEnabled(false, deactivateOnStop: !willStartWarmKeepAlive)
            }
            if willStartWarmKeepAlive {
                startBackgroundWarmKeepAlive()
            }
        } else if phase == .inactive {
            if bridge.isConnected
                && !store.isExiting
                && store.backgroundSuspendState != .zeroPowerSuspended
                && store.faceIdUnlockPhase != .authenticating
                && !store.isPipMode
                && !pipManager.isActive
                && !store.bgAutoPipEnabled
                && !store.micActive
                && !bridge.isMicCaptureActive {
                _ = bgKeepAlive.start(preserveMovieMode: false)
            }
        } else if phase == .active {
            bgEpoch &+= 1
            bgTimeoutTask?.cancel()
            bgTimeoutTask = nil
            let hadBgKeepAlive = bgKeepAlive.isActive
            let shouldDeactivate = (wasBackgrounded || hadBgKeepAlive)
                && (!bridge.isConnected || (!store.soundEnabled && !store.isPipMode && !pipManager.isActive && !store.micActive))
            bgKeepAlive.stop(deactivateSession: shouldDeactivate)
            if bridge.isConnected && store.soundEnabled {
                bridge.audioEngine.restorePlaybackCategoryIfNeeded(
                    reactivate: true,
                    preserveMovieMode: store.isPipMode || pipManager.isActive || store.bgAutoPipEnabled
                )
            }
            if bgTaskId != UIBackgroundTaskIdentifier.invalid {
                UIApplication.shared.endBackgroundTask(bgTaskId)
                bgTaskId = UIBackgroundTaskIdentifier.invalid
            }

            if store.backgroundSuspendState == .zeroPowerSuspended {
                resumeFromBackgroundSuspension()
            } else if wasBackgrounded && !store.isPipMode {
                wasBackgrounded = false
                bgEnteredAt = nil
                videoController.recreateDisplayLayer()
                bridge.setVideoPaused(false)
                if !bridge.isConnected {
                    resumeFromBackgroundSuspension()
                } else {
                    store.backgroundSuspendState = .active
                    let prevSubmittedAt = videoController.lastSubmittedFrameAt?.timeIntervalSinceReferenceDate ?? 0
                    bridge.requestIdr()
                    resumeWatchdogTask?.cancel()
                    resumeWatchdogTask = Task { @MainActor in
                        try? await Task.sleep(nanoseconds: 1_500_000_000)
                        guard !Task.isCancelled else { return }
                        let curSubmittedAt = videoController.lastSubmittedFrameAt?.timeIntervalSinceReferenceDate ?? 0
                        if !bridge.isConnected || curSubmittedAt <= prevSubmittedAt {
                            resumeFromBackgroundSuspension()
                        }
                    }
                }
            } else if bridge.isConnected {
                bridge.setVideoPaused(false)
                if store.backgroundSuspendState != .active {
                    store.backgroundSuspendState = .active
                }
            }
            lastPasteboardChangeCount = UIPasteboard.general.changeCount
        }
    }

    @MainActor
    private func runToolbarAutoHideTask() async {
        guard !store.toolbarCollapsed && !store.showDrawer && !store.showKeyboard && !store.showKeymapEditor else { return }
        let shouldAutoHide = store.autoHideToolbar == .always || (store.autoHideToolbar == .fullscreen && store.isLandscape)
        guard shouldAutoHide else { return }
        let waitNs: UInt64 = store.autoHideToolbar == .always ? 2_000_000_000 : 2_400_000_000
        try? await Task.sleep(nanoseconds: waitNs)
        guard !Task.isCancelled && !store.showDrawer && !store.showKeyboard && !store.showKeymapEditor else { return }
        withAnimation(.spring(response: 0.28, dampingFraction: 0.86)) {
            store.toolbarCollapsed = true
        }
    }

    @MainActor
    private func runFirstFrameWatchdogTask() async {
        guard bridge.isConnected && !bridge.hasFirstVideoFrame else {
            if bridge.hasFirstVideoFrame {
                firstFrameStallReason = nil
                firstFrameAutoFallbackTried = false
            }
            return
        }
        firstFrameStallReason = nil
        var waitStartedAt = ProcessInfo.processInfo.systemUptime
        var codecFallbackSent = false
        var stallHandled = false
        var hadTerminalCaptureBlock = false
        while !Task.isCancelled && bridge.isConnected && !bridge.hasFirstVideoFrame {
            if bridge.authChallengeRequired
                || isCaptureBlockedByWinlogonService
                || store.hostUpdateActive
                || store.backgroundSuspendState == .zeroPowerSuspended
                || scenePhase != .active
            {
                waitStartedAt = ProcessInfo.processInfo.systemUptime
                codecFallbackSent = false
                stallHandled = false
                hadTerminalCaptureBlock = false
                firstFrameStallReason = nil
                try? await Task.sleep(nanoseconds: 400_000_000)
                continue
            }
            let captureBlock = bridge.captureBlockedReason.trimmingCharacters(in: .whitespacesAndNewlines)
            if captureBlock.hasPrefix("capture_start_failed:") {
                // An explicit terminal source failure cannot be fixed by a codec downgrade or relay retry.
                hadTerminalCaptureBlock = true
                waitStartedAt = ProcessInfo.processInfo.systemUptime
                codecFallbackSent = false
                stallHandled = false
                firstFrameStallReason = Self.localizedFirstFrameBlockedReason(captureBlock)
                try? await Task.sleep(nanoseconds: 1_500_000_000)
                continue
            }
            if hadTerminalCaptureBlock {
                hadTerminalCaptureBlock = false
                firstFrameStallReason = nil
            }
            if stallHandled {
                if let mapped = Self.localizedFirstFrameBlockedReason(bridge.captureBlockedReason),
                   firstFrameStallReason != mapped {
                    firstFrameStallReason = mapped
                }
                bridge.requestIdr()
                try? await Task.sleep(nanoseconds: 1_500_000_000)
                continue
            }
            let elapsed = ProcessInfo.processInfo.systemUptime - waitStartedAt
            if elapsed >= 3.0 && !codecFallbackSent {
                codecFallbackSent = true
                bridge.requestCodecFallback(fromCodec: 2, toCodec: 1, reason: "first_frame_timeout")
                bridge.requestIdr()
            } else if elapsed >= 6.0 {
                let blocked = bridge.captureBlockedReason.trimmingCharacters(in: .whitespacesAndNewlines)
                let onRelayPath = bridge.telemetry.isRelayOnly
                let noVideoArrived = (bridge.lastVideoFrameAt == .distantPast)
                if blocked.isEmpty
                    && !firstFrameAutoFallbackTried
                    && !onRelayPath
                    && noVideoArrived
                    && (store.allowPureRelay || store.allowCfRelay)
                {
                    firstFrameAutoFallbackTried = true
                    // Automatic fallback stays within this user request.
                    // The explicit retry button below still starts a new request.
                    if bridge.retryStartupRelay() { return }
                }
                stallHandled = true
                if let mapped = Self.localizedFirstFrameBlockedReason(blocked) {
                    firstFrameStallReason = mapped
                } else if noVideoArrived {
                    firstFrameStallReason = "未收到远程画面数据，请检查网络后重试"
                } else {
                    firstFrameStallReason = "被控端桌面画面准备超时，请重试"
                }
                try? await Task.sleep(nanoseconds: 1_500_000_000)
                continue
            } else {
                bridge.requestIdr()
            }
            try? await Task.sleep(nanoseconds: 400_000_000)
        }
    }

    private func videoAndOverlaysStage(hudTopPad: CGFloat, hudLeadPad: CGFloat, zoomTrailPad: CGFloat,
                                       statusCenterShift: CGSize, connectingInsets: EdgeInsets) -> some View {
        GeometryReader { geo in
            let activeDisp = bridge.displays.first(where: { $0.index == bridge.activeDisplayIndex })
            let fallbackAspect = activeDisp.map { CGFloat(max(1, $0.width)) / CGFloat(max(1, $0.height)) } ?? (16.0 / 9.0)
            let effectiveAspect = bridge.hasFirstVideoFrame ? liveAspect : fallbackAspect

            ZStack(alignment: .topLeading) {
                H264DisplayLayerView(
                    controller: videoController,
                    zoomScale: $zoomScale,
                    panOffset: $panOffset,
                    keyboardPanY: keyboardPanY,
                    pinchZoomEnabled: store.pinchZoomEnabled,
                    resetZoomTick: resetZoomTick,
                    onTouch: handleCanvasTouch,
                    onTwoFingerScroll: { dx, dy in
                        if !store.viewOnly { bridge.sendMouseWheel(dx: dx, dy: dy) }
                    },
                    onTwoFingerRightClick: {
                        if !store.viewOnly {
                            store.triggerHapticClick()
                            alignVisibleCursor()
                            let cx = Float(cursorModel.norm.x)
                            let cy = Float(cursorModel.norm.y)
                            bridge.sendMouseButtonAt(x: cx, y: cy, button: 2, pressed: true)
                            bridge.sendMouseButtonAt(x: cx, y: cy, button: 2, pressed: false)
                        }
                    },
                    onThreeFingerMiddleClick: {
                        guard !store.viewOnly, usesTrackpad else { return }
                        store.triggerHapticClick()
                        alignVisibleCursor()
                        let cx = Float(cursorModel.norm.x)
                        let cy = Float(cursorModel.norm.y)
                        bridge.sendMouseButtonAt(x: cx, y: cy, button: 3, pressed: true)
                        bridge.sendMouseButtonAt(x: cx, y: cy, button: 3, pressed: false)
                    },
                    onThreeFingerQuickTap: { cx, cy in
                        togglePrecisionPointerMode(
                            at: CGPoint(x: CGFloat(cx), y: CGFloat(cy)),
                            fromThreeFingerTap: true
                        )
                    },
                    onThreeFingerHoldRightClick: { cx, cy in
                        guard !store.viewOnly, !usesTrackpad, !store.tabletTouchMode else { return }
                        releaseHeldDragIfNeeded()
                        cancelLongPressHalo()
                        let clamped = CGPoint(x: CGFloat(min(1, max(0, cx))), y: CGFloat(min(1, max(0, cy))))
                        let targetNorm = store.precisionPointerMode ? cursorModel.norm : clamped
                        cursorModel.norm = targetNorm
                        store.triggerHapticLock()
                        let rx = Float(targetNorm.x)
                        let ry = Float(targetNorm.y)
                        bridge.sendMouseButtonAt(x: rx, y: ry, button: 2, pressed: true)
                        bridge.sendMouseButtonAt(x: rx, y: ry, button: 2, pressed: false)
                    },
                    onCanvasTouchActiveChanged: { active in
                        if store.canvasExtraTouchActive != active {
                            store.canvasExtraTouchActive = active
                        }
                    },
                    isTouchMode: !usesTrackpad,
                    isPrecisionPointerMode: store.precisionPointerMode,
                    isTabletTouchMode: store.tabletTouchMode,
                    allowOneFingerInertiaScroll: !usesTrackpad && !store.tabletTouchMode && !store.precisionPointerMode && zoomScale <= 1.01,
                    onTwoFingerPrecisionToggle: { cx, cy in
                        togglePrecisionPointerMode(at: CGPoint(x: CGFloat(cx), y: CGFloat(cy)))
                    },
                    onOneFingerScroll: { dx, dy in
                        if !store.viewOnly {
                            bridge.sendMouseWheel(dx: dx, dy: dy)
                        }
                    },
                    onTwoFingerScrollAnchor: { nx, ny in
                        if !store.viewOnly {
                            let clamped = CGPoint(x: CGFloat(min(1, max(0, nx))), y: CGFloat(min(1, max(0, ny))))
                            cursorModel.norm = clamped
                            bridge.sendMouseAbs(x: Float(clamped.x), y: Float(clamped.y))
                        }
                    },
                    canStartOneFingerInertia: {
                        touchScratch.isOneFingerScrolling
                    },
                    onNativeTouchFrame: { pointerIds, phases, xs, ys in
                        if !store.viewOnly || phases.allSatisfy({ $0 == 4 }) {
                            bridge.sendTouchFrame(pointerIds: pointerIds, phases: phases, xs: xs, ys: ys)
                        }
                    },
                    onPencil: handlePencil,
                    onNativeTap: { x, y in
                        guard !store.viewOnly else { return }
                        cursorModel.norm = CGPoint(x: CGFloat(x), y: CGFloat(y))
                        if store.showKeyboard { followKeyboardTarget() }
                        if store.fullscreenWindowGuideActive {
                            triggerFullscreenWindow(atX: x, y: y)
                        }
                    },
                    onPointerHover: { x, y in
                        guard isAbsoluteIndirectPointerActive, bridge.isConnected, !store.showDrawer, !store.showKeymapEditor, !store.showFloatingHandwriting else { return }
                        if store.activePointerSource != .indirectAbsolute {
                            store.activePointerSource = .indirectAbsolute
                            syncHostCursorVisibility()
                        }
                        cursorModel.norm = CGPoint(x: CGFloat(x), y: CGFloat(y))
                        bridge.sendMouseAbs(x: x, y: y)
                    },
                    onIndirectScroll: { dx, dy in
                        guard isAbsoluteIndirectPointerActive, bridge.isConnected, !store.showDrawer, !store.showKeymapEditor, !store.showFloatingHandwriting else { return }
                        bridge.sendMouseWheel(dx: dx, dy: dy)
                    },
                    onPointerPrimaryButton: { x, y, pressed in
                        guard bridge.isConnected else { return }
                        if pressed {
                            guard isAbsoluteIndirectPointerActive, !store.showDrawer, !store.showKeymapEditor, !store.showFloatingHandwriting else { return }
                        }
                        if store.activePointerSource != .indirectAbsolute {
                            store.activePointerSource = .indirectAbsolute
                            syncHostCursorVisibility()
                        }
                        cursorModel.norm = CGPoint(x: CGFloat(x), y: CGFloat(y))
                        bridge.sendMouseButtonAt(x: x, y: y, button: 1, pressed: pressed)
                        if !pressed && store.fullscreenWindowGuideActive {
                            triggerFullscreenWindow(atX: x, y: y)
                        }
                    },
                    onPointerSecondaryButton: { x, y, pressed in
                        guard bridge.isConnected else { return }
                        if pressed {
                            guard isAbsoluteIndirectPointerActive, !store.showDrawer, !store.showKeymapEditor, !store.showFloatingHandwriting else { return }
                        }
                        if store.activePointerSource != .indirectAbsolute {
                            store.activePointerSource = .indirectAbsolute
                            syncHostCursorVisibility()
                        }
                        cursorModel.norm = CGPoint(x: CGFloat(x), y: CGFloat(y))
                        bridge.sendMouseButtonAt(x: x, y: y, button: 2, pressed: pressed)
                    },
                    hideSystemPointerInVideoRect: isAbsoluteIndirectPointerActive
                        && bridge.isConnected
                        && bridge.hasFirstVideoFrame
                        && !store.showDrawer
                        && !store.showKeymapEditor
                        && !store.showFloatingHandwriting,
                    isGcMouseCapturing: {
                        isRelativeLockedMouseActive
                            || store.externalMouseMode == .disabled
                            || (!QlinkOrientationManager.isPad
                                && hasConnectedHardwareMouse
                                && store.externalMouseMode == .autoDesktopAbsolute
                                && pointerLockManager.isSystemLocked)
                    },
                    onStageAttached: { touchScratch.stage = $0 },
                    onViewportGesture: { edgePanDriver.stop(reset: false) }
                )
                .onAppear { stageSize = geo.size }
                .onChange(of: geo.size) { newSize in
                    edgePanDriver.stop(reset: false)
                    stageSize = newSize
                    if store.showKeyboard || !keyboardScreenFrame.isNull {
                        updateKeyboardViewportPan()
                    }
                }

                // Soft Translucent White Tap Ripple (Phone Direct Touch visual feedback)
                if let ripple = tapRipple {
                    IOSTouchTapRippleView()
                        .id(ripple.id)
                        .position(ripple.point)
                        .allowsHitTesting(false)
                }

                // Visible Radial Long-Press Progress Halo & Blue Confirmation Ring (independent of virtual cursor!)
                if let halo = longPressHalo {
                    ZStack {
                        Circle()
                            .stroke(Color.white.opacity(0.24), lineWidth: 3.5)
                            .frame(width: 44, height: 44)
                        Circle()
                            .trim(from: 0, to: max(0.02, longPressHaloProgress))
                            .stroke(
                                halo.confirmed ? RemotePalette.primaryBlue : Color.white.opacity(0.95),
                                style: StrokeStyle(lineWidth: 3.5, lineCap: .round)
                            )
                            .frame(width: 44, height: 44)
                            .rotationEffect(.degrees(-90))
                        if halo.confirmed {
                            Circle()
                                .fill(RemotePalette.primaryBlue.opacity(0.28))
                                .frame(width: 44, height: 44)
                        }
                    }
                    .shadow(color: .black.opacity(0.35), radius: 6, y: 2)
                    .position(halo.point)
                    .allowsHitTesting(false)
                }

                // Frame-Level Single-Owner Cursor Binding (Module 5 / C4-2):
                // On modern Windows Hosts supporting `cursor_omitted`, display local virtual cursor ONLY when
                // Host omitted its cursor on the decoded frame; on macOS / legacy v2.3.0 Hosts, stay visible.
                if shouldUseLocalVirtualCursor
                    && (!bridge.supportsCursorOmittedFlag || bridge.lastFrameCursorOmitted)
                    && bridge.isConnected
                    && bridge.hasFirstVideoFrame
                    && !store.hostUpdateActive
                    && !isCaptureBlockedByWinlogonService
                    && !store.showGuideOverlay
                    && store.backgroundSuspendState == .active {
                    IOSVirtualCursorOverlay(
                        cursor: cursorModel,
                        shapeId: middleButtonHeld ? 12 : bridge.cursorShapeId,
                        isDragging: dragButtonHeld,
                        size: geo.size,
                        videoAspect: effectiveAspect,
                        zoomScale: zoomScale,
                        panOffset: panOffset,
                        keyboardPanY: keyboardPanY
                    )
                    .allowsHitTesting(false)
                }

                // Screen Annotation Drawing Overlay mapped strictly onto the active video rect (Watch-Only & Controller modes)
                if store.annotateMode && !store.hostUpdateActive && !isCaptureBlockedByWinlogonService && !store.showGuideOverlay && !store.showDrawer && !store.showKeymapEditor && bridge.isConnected && bridge.hasFirstVideoFrame {
                    Canvas { ctx, size in
                        let viewport = IOSRemoteViewportGeometry(size: size, aspect: effectiveAspect, zoom: zoomScale, pan: panOffset, keyboardY: keyboardPanY)
                        ctx.clip(to: Path(viewport.visibleClip))
                        func normToScreen(_ norm: CGPoint) -> CGPoint {
                            viewport.screenPoint(norm)
                        }
                        let strokeColor = Color(red: 1.0, green: 0.23, blue: 0.36)
                        func drawNorm(_ pts: [CGPoint]) {
                            guard pts.count >= 2 else { return }
                            var path = Path()
                            path.move(to: normToScreen(pts[0]))
                            for pt in pts.dropFirst() {
                                path.addLine(to: normToScreen(pt))
                            }
                            ctx.stroke(path, with: .color(strokeColor), style: StrokeStyle(lineWidth: 3.5, lineCap: .round, lineJoin: .round))
                        }
                        for s in annStrokes { drawNorm(s.points) }
                        drawNorm(currentAnnStroke)
                    }
                    .contentShape(Rectangle())
                    .gesture(
                        DragGesture(minimumDistance: 0)
                            .onChanged { value in
                                let viewport = IOSRemoteViewportGeometry(size: geo.size, aspect: effectiveAspect, zoom: zoomScale, pan: panOffset, keyboardY: keyboardPanY)
                                // Touches that start in black bars do not become remote annotations.
                                guard viewport.containsVisible(value.startLocation) else { return }
                                let pt = viewport.normalizedPoint(value.location)
                                let nx = pt.x
                                let ny = pt.y
                                if currentAnnStroke.isEmpty {
                                    annStrokeSeq &+= 1
                                    annSentCount = 0
                                    currentAnnStroke.append(pt)
                                    flushAnnDelta(force: true)
                                } else if let last = currentAnnStroke.last,
                                          hypot(nx - last.x, ny - last.y) >= 0.0035,
                                          currentAnnStroke.count < 1024 {
                                    currentAnnStroke.append(pt)
                                    flushAnnDelta(force: false)
                                }
                            }
                            .onEnded { _ in
                                flushAnnDelta(force: true)
                                if !currentAnnStroke.isEmpty {
                                    annStrokes.append((points: currentAnnStroke, createdAt: Date()))
                                    currentAnnStroke.removeAll()
                                }
                                annSentCount = 0
                            }
                    )
                    .task(id: annStrokes.count) {
                        while !annStrokes.isEmpty && !Task.isCancelled {
                            try? await Task.sleep(nanoseconds: 250_000_000)
                            let now = Date()
                            annStrokes.removeAll { now.timeIntervalSince($0.createdAt) >= 8.0 }
                        }
                    }
                }

                // Top-left Compact Expandable Network HUD (only after first frame + telemetry ready so never flashes orange "恢复中")
                if bridge.isConnected
                    && bridge.hasFirstVideoFrame
                    && hudTelemetryReady
                    && !store.isPipMode
                    && !store.hostUpdateActive
                    && !isCaptureBlockedByWinlogonService
                    && !store.showGuideOverlay
                    && store.backgroundSuspendState == .active {
                    Group {
                        if store.showDesktopNetworkHud {
                            IOSRemoteNetworkHudView(bridge: bridge, store: store)
                        } else {
                            IOSRemoteLinkSignal(bridge: bridge, telemetryStore: bridge.telemetryStore)
                                .padding(.horizontal, 8)
                                .padding(.vertical, 6)
                                .background(.black.opacity(0.50), in: Capsule())
                                .allowsHitTesting(false)
                        }
                    }
                    .padding(.leading, hudLeadPad)
                    .padding(.top, hudTopPad)
                }

                // Ultra-compact translucent Zoom Reset Pill tucked in top-end safe corner, auto-dimming to 0.38 after 2s idle
                if bridge.isConnected
                    && bridge.hasFirstVideoFrame
                    && zoomScale > 1.03
                    && !store.hostUpdateActive
                    && !isCaptureBlockedByWinlogonService
                    && !store.showGuideOverlay
                    && store.backgroundSuspendState == .active {
                    HStack {
                        Spacer()
                        Button {
                            zoomPillDimmed = false
                            resetZoomTick &+= 1
                            store.triggerHapticSelection()
                        } label: {
                            HStack(spacing: 3) {
                                Text(String(format: "%.1fx", zoomScale))
                                    .font(.system(size: 10, weight: .semibold).monospacedDigit())
                                Image(systemName: "arrow.counterclockwise")
                                    .font(.system(size: 9.5, weight: .bold))
                            }
                            .foregroundStyle(.white.opacity(0.95))
                            .padding(.horizontal, 7.5)
                            .padding(.vertical, 3.5)
                            .background(Color.black.opacity(0.46), in: Capsule())
                            .overlay(Capsule().strokeBorder(Color.white.opacity(0.18), lineWidth: 0.6))
                        }
                        .buttonStyle(.plain)
                        .opacity(zoomPillDimmed ? 0.38 : 0.92)
                    }
                    .padding(.trailing, zoomTrailPad)
                    .padding(.top, hudTopPad + ((store.viewOnly || store.annotateMode) ? 40 : 0))
                }

                // Req 2 & Issue 6: Pure-Black Connecting Screen with concise Chinese status & instant reconnect option
                // Never flash connecting/disconnected overlay during exit dissolve!
                // (`IOSBlackHostUpdateOverlay` is rendered at the outer ZStack top layer `zIndex(94)`.)
                if !store.isExiting && !store.hostUpdateActive && store.backgroundSuspendState == .zeroPowerSuspended {
                    iosBackgroundSuspendedOverlay
                        .opacity(store.isExiting ? 0 : 1)
                        .transition(.opacity)
                } else if !store.isExiting && !store.hostUpdateActive && store.backgroundSuspendState == .autoResuming && firstFrameStallReason == nil && !isCaptureBlockedByWinlogonService && !bridge.authChallengeRequired {
                    iosAutoResumingOverlay
                        .opacity(store.isExiting ? 0 : 1)
                        .transition(.opacity)
                } else if !store.isExiting && !store.hostUpdateActive && isCaptureBlockedByWinlogonService {
                    winlogonServiceBlockedOverlay
                        .opacity(store.isExiting ? 0 : 1)
                        .transition(.opacity)
                } else if !store.isExiting && !store.hostUpdateActive && (!bridge.isConnected || !bridge.hasFirstVideoFrame) {
                    let trimmedBridgeStatus = bridge.statusText.trimmingCharacters(in: .whitespacesAndNewlines)
                    let isDisconnectedOrFailed = !bridge.isConnected && !bridge.connectionAttemptActive
                        && (trimmedBridgeStatus.contains("断开") || trimmedBridgeStatus.contains("失败") || trimmedBridgeStatus.contains("超时") || trimmedBridgeStatus.contains("不在线"))
                    let isFirstFrameStalled = bridge.isConnected && !bridge.hasFirstVideoFrame && !bridge.authChallengeRequired && firstFrameStallReason != nil
                    let stageText: String = bridge.authChallengeRequired
                        ? "等待输入协助验证码"
                        : (isFirstFrameStalled
                            ? (firstFrameStallReason ?? "被控端桌面画面准备超时，请重试")
                            : (bridge.isConnected
                                ? "同步桌面画面..."
                                : (trimmedBridgeStatus.isEmpty ? "连接信令服务..." : trimmedBridgeStatus)))
                    let stageIndex: Int = {
                        if bridge.isConnected { return 4 }
                        if stageText.contains("加密通道") { return 3 }
                        if stageText.contains("P2P") || stageText.contains("打洞") || stageText.contains("中转") { return 2 }
                        if stageText.contains("验证") || stageText.contains("密钥") || stageText.contains("协助") { return 1 }
                        return 0
                    }()
                    IOSBlackConnectingOverlay(
                        statusText: stageText,
                        stageIndex: (isDisconnectedOrFailed || isFirstFrameStalled) ? -1 : stageIndex,
                        showReconnect: isDisconnectedOrFailed || isFirstFrameStalled,
                        onReconnect: {
                            firstFrameStallReason = nil
                            if firstFrameAutoFallbackTried && bridge.telemetry.isRelayOnly && (store.allowPureRelay || store.allowCfRelay) {
                                onForceRelayReconnect()
                            } else {
                                onToggleRelayReconnect(store.forceRelayBoost)
                            }
                        },
                        contentInsets: connectingInsets,
                        statusCenterShift: statusCenterShift,
                        onExit: performExit
                    )
                    .opacity(store.isExiting ? 0 : 1)
                    .transition(.identity)
                }
            }
        }
    }

    private static func localizedFirstFrameBlockedReason(_ raw: String) -> String? {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return nil }
        if trimmed == "winlogon_requires_service" {
            return "被控电脑正处于 Windows 锁屏界面，请先安装并启动系统服务或手动解锁电脑后重试"
        }
        if trimmed.hasPrefix("capture_start_failed:capture_open:") {
            return "被控端画面采集无法启动"
        }
        if trimmed.hasPrefix("capture_start_failed:encoder_open:") {
            return "被控端视频编码器无法启动"
        }
        if trimmed.hasPrefix("first_frame_timeout:no_encoder:") {
            return "被控端视频编码器不可用，请检查显卡驱动或重启被控端后重试"
        }
        if trimmed.hasPrefix("first_frame_timeout:") {
            return "被控端桌面画面采集超时，请检查显示器状态后重试"
        }
        let hasCjk = trimmed.unicodeScalars.contains { (0x4E00...0x9FFF).contains($0.value) }
        if hasCjk {
            return trimmed
        }
        return "被控端桌面画面准备异常，请重试"
    }

    private func validHostVersion(_ raw: String) -> String? {
        let version = AppUpdater.normalizedVersion(raw)
        let core = version.split(whereSeparator: { $0 == "-" || $0 == "+" }).first ?? ""
        let components = core.split(separator: ".", omittingEmptySubsequences: false)
        guard components.count >= 2, components.allSatisfy({ !$0.isEmpty && $0.allSatisfy(\.isNumber) }) else { return nil }
        return version
    }

    private func triggerPostReconnectHostUpdateVerificationIfReady() {
        guard bridge.isConnected,
              store.hostUpdateActive,
              store.hostUpdateAwaitingReconnect,
              store.hostUpdateSawDisconnect else { return }

        store.hostUpdateProgress = 0.99
        store.hostUpdateStatusText = "正在核验被控端版本..."

        // Only current host_status can repopulate these fields after the bridge's connection reset.
        let rawResult = bridge.lastUpdateResult
        if !rawResult.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty,
           rawResult != store.hostUpdatePreviousResult,
           let reason = RemoteSessionStore.parseHostUpdateFailureReason(rawResult) {
            store.hostUpdateFailed = true
            store.hostUpdateAwaitingReconnect = false
            store.hostUpdateStatusText = "被控端更新未完成：\(reason)"
            return
        }
        // A transport handshake, first submitted video frame, or missing version alone cannot prove this update.
        let terminalCaptureFailure = bridge.captureBlockedReason.hasPrefix("capture_start_failed:")
        guard bridge.hasFirstVideoFrame || isCaptureBlockedByWinlogonService || terminalCaptureFailure,
              let actual = validHostVersion(bridge.hostAppVersion) else { return }
        // An explicitly failed capture can coexist with a verified new host version. Reporting
        // the version does not mark the picture recovered; dismissing this overlay reveals its actual error.

        let expected = store.hostUpdateExpectedVersion.flatMap(validHostVersion)
        let previous = validHostVersion(store.hostUpdatePreviousVersion)
        let reachedExpected = expected.map { AppUpdater.compareVersions(actual, $0) != .orderedAscending } ?? false
        let advancedFromPrevious = previous.map { AppUpdater.compareVersions(actual, $0) == .orderedDescending } ?? false
        // Never false-report success on v2.3.0 -> v2.3.0: when previous version is known,
        // actual version must strictly advance (and also reach expected if specified).
        let verified: Bool = {
            if previous != nil {
                return expected != nil ? (advancedFromPrevious && reachedExpected) : advancedFromPrevious
            }
            return expected != nil && reachedExpected
        }()
        guard verified else { return }

        store.dismissRemoteHostUpdate()
        store.triggerHapticSuccess()
        store.showTransientToast(advancedFromPrevious
            ? "被控端已成功更新至 v\(actual)"
            : "被控端已达到目标版本 v\(actual)", duration: 3.5)
    }

    @ViewBuilder
    private func proactiveHostUpdateModal(info: RemoteHostUpdateInfo) -> some View {
        let targetVerLabel = AppUpdater.normalizedVersion(info.version)
        let rawHostVer = bridge.hostAppVersion.trimmingCharacters(in: .whitespacesAndNewlines)
        let currentVersionLabel = rawHostVer.isEmpty
            ? "未知"
            : "v\(AppUpdater.normalizedVersion(rawHostVer))"
        let bullets = Array(info.notes.prefix(3))

        ZStack {
            Color.black.opacity(0.50)
                .ignoresSafeArea()
                .onTapGesture {
                    withAnimation(.easeOut(duration: 0.18)) {
                        store.hostUpdatePromptInfo = nil
                    }
                }

            VStack(alignment: .leading, spacing: 14) {
                HStack(spacing: 10) {
                    ZStack {
                        Circle()
                            .fill(RemotePalette.primaryBlue.opacity(0.22))
                            .frame(width: 36, height: 36)
                        Image(systemName: "arrow.down.circle.fill")
                            .font(.system(size: 19, weight: .semibold))
                            .foregroundStyle(RemotePalette.primaryBlue)
                    }
                    VStack(alignment: .leading, spacing: 2) {
                        Text("被控端可更新至 v\(targetVerLabel)")
                            .font(.system(size: 16, weight: .bold))
                            .foregroundStyle(.white)
                            .lineLimit(1)
                            .minimumScaleFactor(0.85)
                        Text("当前版本 \(currentVersionLabel)")
                            .font(.system(size: 12, weight: .medium))
                            .foregroundStyle(.white.opacity(0.66))
                    }
                    Spacer(minLength: 0)
                }

                VStack(alignment: .leading, spacing: 7) {
                    ForEach(Array(bullets.enumerated()), id: \.offset) { _, line in
                        HStack(alignment: .top, spacing: 7) {
                            Circle()
                                .fill(RemotePalette.primaryBlue.opacity(0.9))
                                .frame(width: 5, height: 5)
                                .padding(.top, 6)
                            Text(line)
                                .font(.system(size: 13, weight: .regular))
                                .foregroundStyle(.white.opacity(0.88))
                                .fixedSize(horizontal: false, vertical: true)
                        }
                    }
                }
                .padding(.vertical, 2)

                VStack(spacing: 9) {
                    Button {
                        store.triggerHapticClick()
                        withAnimation(.easeOut(duration: 0.18)) {
                            store.hostUpdatePromptInfo = nil
                            store.showDrawer = false
                            drawerExpanded = false
                        }
                        store.hostUpdateExpectedVersion = info.version
                        store.startRemoteHostUpdate(bridge: bridge, expectedVersion: info.version)
                    } label: {
                        Text("立即一键更新")
                            .font(.system(size: 14.5, weight: .semibold))
                            .foregroundStyle(.white)
                            .frame(maxWidth: .infinity)
                            .frame(height: 42)
                            .background(RemotePalette.primaryBlue, in: RoundedRectangle(cornerRadius: 13, style: .continuous))
                    }
                    .buttonStyle(.plain)

                    HStack(spacing: 10) {
                        Button {
                            withAnimation(.easeOut(duration: 0.18)) {
                                store.hostUpdatePromptInfo = nil
                            }
                        } label: {
                            Text("稍后再说")
                                .font(.system(size: 13, weight: .medium))
                                .foregroundStyle(.white.opacity(0.86))
                                .frame(maxWidth: .infinity)
                                .frame(height: 36)
                                .background(Color.white.opacity(0.10), in: RoundedRectangle(cornerRadius: 11, style: .continuous))
                        }
                        .buttonStyle(.plain)

                        Button {
                            store.dismissHostUpdate(deviceId: targetId, version: info.version)
                            withAnimation(.easeOut(duration: 0.18)) {
                                store.hostUpdatePromptInfo = nil
                            }
                        } label: {
                            Text("忽略此版本")
                                .font(.system(size: 13, weight: .medium))
                                .foregroundStyle(.white.opacity(0.62))
                                .frame(maxWidth: .infinity)
                                .frame(height: 36)
                                .background(Color.white.opacity(0.06), in: RoundedRectangle(cornerRadius: 11, style: .continuous))
                        }
                        .buttonStyle(.plain)
                    }
                }
            }
            .padding(20)
            .frame(maxWidth: 344)
            .background(
                RoundedRectangle(cornerRadius: 24, style: .continuous)
                    .fill(.ultraThinMaterial)
                    .overlay(
                        RoundedRectangle(cornerRadius: 24, style: .continuous)
                            .fill(Color(red: 0.07, green: 0.08, blue: 0.11).opacity(0.66))
                    )
            )
            .overlay(
                RoundedRectangle(cornerRadius: 24, style: .continuous)
                    .strokeBorder(
                        LinearGradient(
                            colors: [Color.white.opacity(0.32), Color.white.opacity(0.08)],
                            startPoint: .top,
                            endPoint: .bottom
                        ),
                        lineWidth: 0.9
                    )
            )
            .shadow(color: .black.opacity(0.45), radius: 24, y: 12)
            .padding(.horizontal, 20)
        }
    }

    @ViewBuilder
    private var winlogonServiceBlockedOverlay: some View {
        ZStack {
            Color.black.opacity(0.88).ignoresSafeArea()

            VStack(spacing: 14) {
                ZStack {
                    Circle()
                        .fill(Color.orange.opacity(0.18))
                        .frame(width: 48, height: 48)
                    Image(systemName: "lock.shield.fill")
                        .font(.system(size: 23, weight: .semibold))
                        .foregroundStyle(Color(red: 1.0, green: 0.72, blue: 0.28))
                }

                Text("Windows 锁屏画面暂不可见")
                    .font(.system(size: 16.5, weight: .bold))
                    .foregroundStyle(.white)
                    .multilineTextAlignment(.center)

                Text("被控电脑正处于 Windows 锁屏界面，但尚未安装或启动「QlinkHostService」系统服务，无法捕获安全桌面。\n请在电脑端安装并启动系统服务（或先手动解锁电脑）后重试。")
                    .font(.system(size: 13, weight: .regular))
                    .foregroundStyle(.white.opacity(0.78))
                    .multilineTextAlignment(.center)
                    .lineSpacing(3)
                    .fixedSize(horizontal: false, vertical: true)

                if !store.viewOnly && !bridge.authChallengeRequired {
                    let bioState = SystemPermissionsManager.currentBiometricsState()
                    let unlockLabel: String = {
                        if bioState.icon == "touchid" { return "使用触控 ID 解锁电脑" }
                        if bioState.icon == "faceid" { return "使用面容 ID 解锁电脑" }
                        return "解锁电脑"
                    }()
                    Button {
                        handleFaceIdCapsuleTap()
                    } label: {
                        HStack(spacing: 7) {
                            Image(systemName: bioState.icon)
                                .font(.system(size: 14, weight: .medium))
                            Text(unlockLabel)
                                .font(.system(size: 13.5, weight: .semibold))
                        }
                        .foregroundStyle(.white)
                        .frame(maxWidth: .infinity)
                        .frame(height: 40)
                        .background(Color.white.opacity(0.16), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                    }
                    .buttonStyle(.plain)
                }

                HStack(spacing: 10) {
                    Button {
                        store.triggerHapticClick()
                        bridge.requestIdr()
                        onToggleRelayReconnect(store.forceRelayBoost)
                    } label: {
                        Text("重试连接")
                            .font(.system(size: 13.5, weight: .semibold))
                            .foregroundStyle(.white)
                            .frame(maxWidth: .infinity)
                            .frame(height: 40)
                            .background(RemotePalette.primaryBlue, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                    }
                    .buttonStyle(.plain)

                    Button {
                        performExit()
                    } label: {
                        Text("退出远控")
                            .font(.system(size: 13.5, weight: .medium))
                            .foregroundStyle(.white.opacity(0.86))
                            .frame(maxWidth: .infinity)
                            .frame(height: 40)
                            .background(Color.white.opacity(0.12), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                    }
                    .buttonStyle(.plain)
                }
                .padding(.top, 4)
            }
            .padding(22)
            .frame(maxWidth: 352)
            .background(
                RoundedRectangle(cornerRadius: 24, style: .continuous)
                    .fill(.ultraThinMaterial)
                    .overlay(
                        RoundedRectangle(cornerRadius: 24, style: .continuous)
                            .fill(Color(red: 0.08, green: 0.09, blue: 0.12).opacity(0.72))
                    )
            )
            .overlay(
                RoundedRectangle(cornerRadius: 24, style: .continuous)
                    .strokeBorder(
                        LinearGradient(
                            colors: [Color.white.opacity(0.30), Color.white.opacity(0.08)],
                            startPoint: .top,
                            endPoint: .bottom
                        ),
                        lineWidth: 0.9
                    )
            )
            .shadow(color: .black.opacity(0.45), radius: 24, y: 12)
            .padding(.horizontal, 20)
        }
    }

    // MARK: - UU-Style Frosted Liquid Glass Face ID Unlock Views

    @ViewBuilder
    private func faceIdUnlockCapsuleView(
        phase: IOSFaceIdUnlockPhase,
        effectiveLandscape: Bool,
        safeInsets: EdgeInsets
    ) -> some View {
        let bioState = SystemPermissionsManager.currentBiometricsState()
        let isBusy = (phase == .authenticating || phase == .unlocking)
        let readyLabel: String = {
            if bioState.icon == "touchid" { return "使用触控 ID 解锁电脑" }
            if bioState.icon == "faceid" { return "使用面容 ID 解锁电脑" }
            return "使用设备密码解锁电脑"
        }()
        let captionText: String = {
            switch phase {
            case .authenticating: return "正在验证..."
            case .unlocking: return "正在解锁电脑..."
            default: return readyLabel
            }
        }()

        VStack(spacing: 10) {
            Spacer()

            if phase == .ready, let hint = store.faceIdUnlockErrorHint, !hint.isEmpty {
                HStack(spacing: 8) {
                    Image(systemName: "exclamationmark.triangle.fill")
                        .font(.system(size: 12, weight: .semibold))
                        .foregroundStyle(Color(red: 1.0, green: 0.72, blue: 0.28))
                    Text(hint)
                        .font(.system(size: 12, weight: .medium))
                        .foregroundStyle(.white.opacity(0.92))
                        .lineLimit(2)
                        .fixedSize(horizontal: false, vertical: true)
                    Button {
                        store.triggerHapticClick()
                        unlockPasswordDraft = ""
                        store.faceIdUnlockErrorHint = nil
                        withAnimation(.spring(response: 0.28, dampingFraction: 0.86)) {
                            store.faceIdUnlockPhase = .savePassword
                        }
                    } label: {
                        Text("修改密码")
                            .font(.system(size: 11.5, weight: .semibold))
                            .foregroundStyle(.white)
                            .padding(.horizontal, 9)
                            .padding(.vertical, 4)
                            .background(Color.white.opacity(0.16), in: Capsule())
                    }
                    .buttonStyle(.plain)
                }
                .padding(.horizontal, 13)
                .padding(.vertical, 8)
                .background(
                    RoundedRectangle(cornerRadius: 14, style: .continuous)
                        .fill(.ultraThinMaterial)
                        .environment(\.colorScheme, .dark)
                        .overlay(
                            RoundedRectangle(cornerRadius: 14, style: .continuous)
                                .fill(Color.black.opacity(0.56))
                        )
                )
                .overlay(
                    RoundedRectangle(cornerRadius: 14, style: .continuous)
                        .strokeBorder(Color.white.opacity(0.18), lineWidth: 0.6)
                )
                .shadow(color: .black.opacity(0.32), radius: 10, y: 4)
                .padding(.horizontal, 20)
                .transition(.opacity.combined(with: .scale(scale: 0.96)))
            }

            Button {
                handleFaceIdCapsuleTap()
            } label: {
                HStack(spacing: 8) {
                    if isBusy {
                        ProgressView()
                            .controlSize(.small)
                            .tint(.white)
                    } else {
                        Image(systemName: bioState.icon)
                            .font(.system(size: 15, weight: .medium))
                            .foregroundStyle(.white)
                    }
                    Text(captionText)
                        .font(.system(size: 13.5, weight: .semibold))
                        .foregroundStyle(.white)
                        .lineLimit(1)
                }
                .padding(.horizontal, 18)
                .padding(.vertical, 10.5)
                .background(
                    Capsule()
                        .fill(.ultraThinMaterial)
                        .environment(\.colorScheme, .dark)
                        .overlay(Capsule().fill(Color.black.opacity(0.48)))
                )
                .overlay(
                    Capsule()
                        .strokeBorder(
                            LinearGradient(
                                colors: [Color.white.opacity(0.32), Color.white.opacity(0.08)],
                                startPoint: .top,
                                endPoint: .bottom
                            ),
                            lineWidth: 0.6
                        )
                )
                .shadow(color: Color.black.opacity(0.36), radius: 14, y: 6)
            }
            .buttonStyle(IOSFrostedCapsulePressStyle())
            .disabled(isBusy)
            .padding(.bottom, effectiveLandscape ? max(16, safeInsets.bottom + 8) : (safeInsets.bottom + (store.toolbarCollapsed ? 24 : 68)))
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    @ViewBuilder
    private var faceIdServiceGuideModal: some View {
        ZStack {
            Color.black.opacity(0.54)
                .ignoresSafeArea()
                .onTapGesture {
                    withAnimation(.easeOut(duration: 0.18)) {
                        store.faceIdUnlockPhase = .ready
                    }
                }

            VStack(spacing: 14) {
                ZStack {
                    Circle()
                        .fill(Color.white.opacity(0.10))
                        .frame(width: 44, height: 44)
                    Image(systemName: "lock.shield.fill")
                        .font(.system(size: 20, weight: .semibold))
                        .foregroundStyle(Color(red: 1.0, green: 0.72, blue: 0.28))
                }

                Text("需开启被控端系统服务")
                    .font(.system(size: 16, weight: .bold))
                    .foregroundStyle(.white)

                Text("当前电脑端未以「QlinkHostService」系统服务运行，Windows 会拦截锁屏界面的自动解锁注入。请在电脑端开启系统服务后重试，或直接唤起键盘输入密码。")
                    .font(.system(size: 13))
                    .foregroundStyle(.white.opacity(0.80))
                    .multilineTextAlignment(.center)
                    .lineSpacing(3)
                    .fixedSize(horizontal: false, vertical: true)

                Button {
                    withAnimation(.easeOut(duration: 0.18)) {
                        store.faceIdUnlockPhase = .ready
                    }
                } label: {
                    Text("我知道了")
                        .font(.system(size: 14, weight: .semibold))
                        .foregroundStyle(.white)
                        .frame(maxWidth: .infinity)
                        .frame(height: 40)
                        .background(Color.white.opacity(0.15), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                }
                .buttonStyle(.plain)
                .padding(.top, 2)
            }
            .padding(20)
            .frame(maxWidth: 332)
            .background(
                RoundedRectangle(cornerRadius: 22, style: .continuous)
                    .fill(.ultraThinMaterial)
                    .environment(\.colorScheme, .dark)
                    .overlay(
                        RoundedRectangle(cornerRadius: 22, style: .continuous)
                            .fill(Color(red: 0.08, green: 0.09, blue: 0.11).opacity(0.70))
                    )
            )
            .overlay(
                RoundedRectangle(cornerRadius: 22, style: .continuous)
                    .strokeBorder(
                        LinearGradient(
                            colors: [Color.white.opacity(0.30), Color.white.opacity(0.08)],
                            startPoint: .top,
                            endPoint: .bottom
                        ),
                        lineWidth: 0.7
                    )
            )
            .shadow(color: .black.opacity(0.45), radius: 22, y: 10)
            .padding(.horizontal, 24)
        }
    }

    @ViewBuilder
    private var faceIdSavePasswordModal: some View {
        let canSave = !unlockPasswordDraft.isEmpty
        let dismissModalKeyboard = {
            _ = UIApplication.shared.sendAction(#selector(UIResponder.resignFirstResponder), to: nil, from: nil, for: nil)
        }
        ZStack {
            Color.black.opacity(0.56)
                .ignoresSafeArea()
                .onTapGesture {
                    dismissModalKeyboard()
                    withAnimation(.easeOut(duration: 0.18)) {
                        store.faceIdUnlockPhase = .ready
                    }
                }

            GeometryReader { modalGeo in
                ScrollView(.vertical, showsIndicators: false) {
                    VStack {
                        Spacer(minLength: 0)
                        VStack(alignment: .leading, spacing: store.isLandscape ? 10 : 14) {
                            HStack(spacing: 10) {
                                ZStack {
                                    Circle()
                                        .fill(Color.white.opacity(0.10))
                                        .frame(width: 34, height: 34)
                                    Image(systemName: SystemPermissionsManager.currentBiometricsState().icon)
                                        .font(.system(size: 16, weight: .semibold))
                                        .foregroundStyle(.white)
                                }
                                VStack(alignment: .leading, spacing: 2) {
                                    Text("保存锁屏密码以一键解锁")
                                        .font(.system(size: 15, weight: .bold))
                                        .foregroundStyle(.white)
                                    Text("仅加密保存在本机钥匙串，绝不上传云端")
                                        .font(.system(size: 11.5))
                                        .foregroundStyle(.white.opacity(0.66))
                                }
                                Spacer(minLength: 0)
                            }

                            SecureField("输入 Windows 锁屏密码 / PIN", text: $unlockPasswordDraft)
                                .textContentType(.password)
                                .autocorrectionDisabled()
                                .textInputAutocapitalization(.never)
                                .font(.system(size: 14.5))
                                .foregroundStyle(.white)
                                .padding(.horizontal, 12)
                                .padding(.vertical, 9)
                                .background(Color.white.opacity(0.10), in: RoundedRectangle(cornerRadius: 11, style: .continuous))
                                .overlay(
                                    RoundedRectangle(cornerRadius: 11, style: .continuous)
                                        .strokeBorder(Color.white.opacity(0.20), lineWidth: 0.7)
                                )
                                .environment(\.colorScheme, .dark)

                            HStack(spacing: 10) {
                                Button {
                                    dismissModalKeyboard()
                                    withAnimation(.easeOut(duration: 0.18)) {
                                        unlockPasswordDraft = ""
                                        store.faceIdUnlockPhase = .ready
                                    }
                                } label: {
                                    Text("取消")
                                        .font(.system(size: 13.5, weight: .medium))
                                        .foregroundStyle(.white.opacity(0.84))
                                        .frame(maxWidth: .infinity)
                                        .frame(height: 36)
                                        .background(Color.white.opacity(0.10), in: RoundedRectangle(cornerRadius: 11, style: .continuous))
                                }
                                .buttonStyle(.plain)

                                Button {
                                    let pwd = unlockPasswordDraft
                                    guard !pwd.isEmpty else { return }
                                    dismissModalKeyboard()
                                    store.autoUnlockPassword = pwd
                                    store.autoUnlockEnabled = true
                                    store.persist()
                                    unlockPasswordDraft = ""
                                    store.faceIdUnlockErrorHint = nil
                                    store.faceIdUnlockPhase = .ready
                                    // One-step seamless handoff straight into biometric authentication & unlock!
                                    startFaceIdAuthenticationAndUnlock()
                                } label: {
                                    Text("保存并解锁")
                                        .font(.system(size: 13.5, weight: .semibold))
                                        .foregroundStyle(.white)
                                        .frame(maxWidth: .infinity)
                                        .frame(height: 36)
                                        .background(
                                            canSave ? Color.white.opacity(0.24) : Color.white.opacity(0.08),
                                            in: RoundedRectangle(cornerRadius: 11, style: .continuous)
                                        )
                                        .overlay(
                                            RoundedRectangle(cornerRadius: 11, style: .continuous)
                                                .strokeBorder(Color.white.opacity(canSave ? 0.30 : 0.10), lineWidth: 0.6)
                                        )
                                }
                                .buttonStyle(.plain)
                                .disabled(!canSave)
                            }
                        }
                        .padding(store.isLandscape ? 16 : 20)
                        .frame(maxWidth: 340)
                        .background(
                            RoundedRectangle(cornerRadius: 22, style: .continuous)
                                .fill(.ultraThinMaterial)
                                .environment(\.colorScheme, .dark)
                                .overlay(
                                    RoundedRectangle(cornerRadius: 22, style: .continuous)
                                        .fill(Color(red: 0.08, green: 0.09, blue: 0.11).opacity(0.74))
                                )
                        )
                        .overlay(
                            RoundedRectangle(cornerRadius: 22, style: .continuous)
                                .strokeBorder(
                                    LinearGradient(
                                        colors: [Color.white.opacity(0.30), Color.white.opacity(0.08)],
                                        startPoint: .top,
                                        endPoint: .bottom
                                    ),
                                    lineWidth: 0.7
                                )
                        )
                        .shadow(color: .black.opacity(0.45), radius: 22, y: 10)
                        .padding(.horizontal, 24)
                        .padding(.vertical, 12)
                        Spacer(minLength: 0)
                    }
                    .frame(maxWidth: .infinity, minHeight: modalGeo.size.height)
                }
            }
        }
    }

    // MARK: - Three-Stage Background Sleep & Seamless Auto-Resume Overlays

    @ViewBuilder
    private var iosBackgroundSuspendedOverlay: some View {
        ZStack {
            Color.black.opacity(0.86).ignoresSafeArea()

            VStack(spacing: 14) {
                ZStack {
                    Circle()
                        .fill(Color.white.opacity(0.10))
                        .frame(width: 48, height: 48)
                    Image(systemName: "moon.zzz.fill")
                        .font(.system(size: 22, weight: .semibold))
                        .foregroundStyle(.white.opacity(0.90))
                }

                Text("远控已自动休眠省电")
                    .font(.system(size: 16.5, weight: .bold))
                    .foregroundStyle(.white)

                Text("后台宽限期已结束。「\(targetName)」可重新连接。")
                    .font(.system(size: 13))
                    .foregroundStyle(.white.opacity(0.76))
                    .multilineTextAlignment(.center)
                    .lineSpacing(3)
                    .fixedSize(horizontal: false, vertical: true)

                HStack(spacing: 10) {
                    Button {
                        store.triggerHapticClick()
                        resumeFromBackgroundSuspension()
                    } label: {
                        Text("立即恢复连接")
                            .font(.system(size: 13.5, weight: .semibold))
                            .foregroundStyle(.white)
                            .frame(maxWidth: .infinity)
                            .frame(height: 40)
                            .background(RemotePalette.primaryBlue, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                    }
                    .buttonStyle(.plain)

                    Button {
                        performExit()
                    } label: {
                        Text("退出远控")
                            .font(.system(size: 13.5, weight: .medium))
                            .foregroundStyle(.white.opacity(0.86))
                            .frame(maxWidth: .infinity)
                            .frame(height: 40)
                            .background(Color.white.opacity(0.12), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                    }
                    .buttonStyle(.plain)
                }
                .padding(.top, 4)
            }
            .padding(22)
            .frame(maxWidth: 344)
            .background(
                RoundedRectangle(cornerRadius: 24, style: .continuous)
                    .fill(.ultraThinMaterial)
                    .environment(\.colorScheme, .dark)
                    .overlay(
                        RoundedRectangle(cornerRadius: 24, style: .continuous)
                            .fill(Color(red: 0.08, green: 0.09, blue: 0.12).opacity(0.72))
                    )
            )
            .overlay(
                RoundedRectangle(cornerRadius: 24, style: .continuous)
                    .strokeBorder(
                        LinearGradient(
                            colors: [Color.white.opacity(0.30), Color.white.opacity(0.08)],
                            startPoint: .top,
                            endPoint: .bottom
                        ),
                        lineWidth: 0.8
                    )
            )
            .shadow(color: .black.opacity(0.45), radius: 24, y: 12)
            .padding(.horizontal, 20)
        }
    }

    @ViewBuilder
    private var iosAutoResumingOverlay: some View {
        ZStack {
            Color.black.opacity(0.78).ignoresSafeArea()

            HStack(spacing: 10) {
                ProgressView()
                    .controlSize(.small)
                    .tint(.white)
                Text("正在恢复连接...")
                    .font(.system(size: 14, weight: .semibold))
                    .foregroundStyle(.white)
            }
            .padding(.horizontal, 20)
            .padding(.vertical, 12)
            .background(
                Capsule()
                    .fill(.ultraThinMaterial)
                    .environment(\.colorScheme, .dark)
                    .overlay(Capsule().fill(Color.black.opacity(0.50)))
            )
            .overlay(
                Capsule()
                    .strokeBorder(
                        LinearGradient(
                            colors: [Color.white.opacity(0.30), Color.white.opacity(0.08)],
                            startPoint: .top,
                            endPoint: .bottom
                        ),
                        lineWidth: 0.7
                    )
            )
            .shadow(color: .black.opacity(0.38), radius: 16, y: 6)
        }
    }

    private func handleShellDisappear() {
        bridge.setVideoPaused(false)
        videoController.allowBackgroundDecode = false
        textFieldPillTask?.cancel()
        longPressHaloShowTask?.cancel()
        faceIdUnlockWatchdogTask?.cancel()
        faceIdUnlockWatchdogTask = nil
        hudTelemetryFallbackTask?.cancel()
        hudTelemetryFallbackTask = nil
        bridge.onMicCaptureStateChanged = nil
        bridge.onMicPermissionDenied = nil
        bgEpoch &+= 1
        bgTimeoutTask?.cancel()
        bgTimeoutTask = nil
        resumeWatchdogTask?.cancel()
        resumeWatchdogTask = nil
        bgKeepAlive.stop(deactivateSession: true)
        if bgTaskId != UIBackgroundTaskIdentifier.invalid {
            UIApplication.shared.endBackgroundTask(bgTaskId)
            bgTaskId = UIBackgroundTaskIdentifier.invalid
        }
        store.backgroundSuspendState = .active
        store.sessionFirstFrameAt = nil
        firstFrameStallReason = nil
        firstFrameAutoFallbackTried = false
        store.faceIdUnlockPhase = .hidden
        store.faceIdUnlockErrorHint = nil
        store.precisionPointerMode = false
        QlinkPointerLockManager.setLocked(false)
        teardownHardwarePeripherals()
        interruptRemoteInput()
        edgePanDriver.stop(reset: true)
        store.canvasExtraTouchActive = false
        pipManager.teardown()
        store.micActive = false
        bridge.setMicCaptureEnabled(false, deactivateOnStop: true)
        if !QlinkOrientationManager.isPad {
            store.isLandscape = false
            QlinkOrientationManager.resetToHomeDefault()
        }
    }
}

private struct IOSTouchTapRippleView: View {
    @State private var expanded = false

    var body: some View {
        ZStack {
            Circle()
                .fill(Color.white.opacity(expanded ? 0.0 : 0.24))
                .frame(width: expanded ? 46 : 16, height: expanded ? 46 : 16)
            Circle()
                .stroke(Color.white.opacity(expanded ? 0.0 : 0.72), lineWidth: 1.5)
                .frame(width: expanded ? 48 : 16, height: expanded ? 48 : 16)
        }
        .onAppear {
            withAnimation(.easeOut(duration: 0.26)) {
                expanded = true
            }
        }
    }
}
