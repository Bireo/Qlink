#if os(macOS)
import AppKit
import AVFoundation
import Carbon.HIToolbox
import CoreGraphics
import QlinkCore
import SwiftUI

/// 原生 macOS 零拷贝 VideoToolbox / AVSampleBufferDisplayLayer 远控画布：
/// - 精准计算 Contain / Fill 视口坐标投影
/// - 游戏锁鼠模式（`CGAssociateMouseAndMouseCursorPosition(false)` + 相对位移 `sendMouseRel` + 失焦自动解锁）
/// - 13 种远端光标形状同步
/// - `NSTextInputClient` 原生输入法（IME）文本直传
/// - 屏幕批注画板实时绘制与发送
struct MacVideoDisplayView: NSViewRepresentable {
    let controller: H264DisplayLayerController
    let bridge: QlinkBridge
    var mapCommandToCtrl: Bool
    var keyMapping: MacKeyMappingConfig = MacKeyMappingConfig()
    var inputEnabled: Bool
    var scaleFill: Bool = false
    var mouseLocked: Bool = false
    var cursorShapeId: Int = 0
    var remoteCursorVisible: Bool = true
    var annotateMode: Bool = false
    var annotationColorArgb: UInt32 = 0xFFFF_3B5C
    var annotationThickness: Float = 4.0
    var completedStrokes: [MacAnnotationStroke] = []
    var onExitMouseLock: (() -> Void)? = nil
    var onCompleteAnnotationStroke: (([CGPoint]) -> Void)? = nil
    var onDisplayPropertiesChanged: ((_ backingScaleFactor: CGFloat, _ maxRefreshHz: Int) -> Void)? = nil

    func makeNSView(context: Context) -> RemoteCanvasNSView {
        let view = RemoteCanvasNSView(controller: controller)
        applyProps(to: view)
        return view
    }

    func updateNSView(_ nsView: RemoteCanvasNSView, context: Context) {
        applyProps(to: nsView)
    }

    private func applyProps(to nsView: RemoteCanvasNSView) {
        nsView.bridge = bridge
        nsView.mapCommandToCtrl = mapCommandToCtrl
        nsView.keyMapping = keyMapping
        nsView.inputEnabled = inputEnabled
        nsView.scaleFill = scaleFill
        nsView.annotateMode = annotateMode
        nsView.annotationColorArgb = annotationColorArgb
        nsView.annotationThickness = annotationThickness
        nsView.completedStrokes = completedStrokes
        nsView.onExitMouseLock = onExitMouseLock
        nsView.onCompleteAnnotationStroke = onCompleteAnnotationStroke
        nsView.onDisplayPropertiesChanged = onDisplayPropertiesChanged
        nsView.updateCursorState(shapeId: cursorShapeId, visible: remoteCursorVisible)
        nsView.setMouseLocked(mouseLocked)
    }

    final class RemoteCanvasNSView: NSView, NSTextInputClient {
        let controller: H264DisplayLayerController
        weak var bridge: QlinkBridge?
        var mapCommandToCtrl: Bool = true
        var keyMapping: MacKeyMappingConfig = MacKeyMappingConfig()
        var inputEnabled: Bool = true
        var scaleFill: Bool = false {
            didSet {
                if oldValue != scaleFill {
                    controller.displayLayer.videoGravity = scaleFill ? .resizeAspectFill : .resizeAspect
                    refreshAnnotationLayer()
                }
            }
        }
        var annotateMode: Bool = false {
            didSet {
                if oldValue != annotateMode {
                    if !annotateMode {
                        activeStrokePoints.removeAll()
                    }
                    refreshAnnotationLayer()
                    window?.invalidateCursorRects(for: self)
                }
            }
        }
        var annotationColorArgb: UInt32 = 0xFFFF_3B5C
        var annotationThickness: Float = 4.0
        var completedStrokes: [MacAnnotationStroke] = [] {
            didSet {
                if oldValue != completedStrokes {
                    refreshAnnotationLayer()
                }
            }
        }
        var onExitMouseLock: (() -> Void)?
        var onCompleteAnnotationStroke: (([CGPoint]) -> Void)?
        var onDisplayPropertiesChanged: ((_ backingScaleFactor: CGFloat, _ maxRefreshHz: Int) -> Void)?

        private var trackingArea: NSTrackingArea?
        private var lastModifierFlags: NSEvent.ModifierFlags = []
        private var isMouseLocked: Bool = false
        nonisolated(unsafe) private var cursorHiddenByLock: Bool = false
        private var remoteShapeId: Int = 0
        private var remoteCursorVisible: Bool = true
        nonisolated(unsafe) private var pendingHideCursorTask: Task<Void, Never>?
        private let transientHideDebounceNs: UInt64 = 250_000_000
        private var activeStrokePoints: [CGPoint] = []
        private let annotationHostLayer = CALayer()
        private var currentBackingScaleFactor: CGFloat = 1.0
        private var lastReportedBackingScaleFactor: CGFloat = 0
        private var lastReportedScreenRefreshHz: Int = 0

        // NSTextInputClient IME state
        private var markedTextStorage = NSMutableAttributedString()
        private var imeMarkedRange = NSRange(location: NSNotFound, length: 0)
        private var imeSelectedRange = NSRange(location: 0, length: 0)
        private var imeConsumedCurrentKey = false
        private var imeWasComposing = false
        private var suppressedKeyUpCodes: Set<UInt16> = []

        nonisolated(unsafe) private var resignKeyObserver: NSObjectProtocol?
        nonisolated(unsafe) private var resignActiveObserver: NSObjectProtocol?
        nonisolated(unsafe) private var screenChangeObserver: NSObjectProtocol?
        nonisolated(unsafe) private var backingChangeObserver: NSObjectProtocol?
        nonisolated(unsafe) private var screenParametersObserver: NSObjectProtocol?

        init(controller: H264DisplayLayerController) {
            self.controller = controller
            super.init(frame: .zero)
            wantsLayer = true
            layer?.backgroundColor = NSColor.black.cgColor
            controller.displayLayer.frame = bounds
            controller.displayLayer.autoresizingMask = [.layerWidthSizable, .layerHeightSizable]
            controller.displayLayer.videoGravity = .resizeAspect
            layer?.addSublayer(controller.displayLayer)

            annotationHostLayer.frame = bounds
            annotationHostLayer.autoresizingMask = [.layerWidthSizable, .layerHeightSizable]
            annotationHostLayer.backgroundColor = NSColor.clear.cgColor
            layer?.addSublayer(annotationHostLayer)

            let prevAspectCb = controller.onVideoAspectChanged
            controller.onVideoAspectChanged = { [weak self] aspect in
                prevAspectCb?(aspect)
                DispatchQueue.main.async { [weak self] in
                    self?.refreshAnnotationLayer()
                }
            }
        }

        @available(*, unavailable)
        required init?(coder: NSCoder) {
            fatalError("init(coder:) has not been implemented")
        }

        deinit {
            pendingHideCursorTask?.cancel()
            pendingHideCursorTask = nil
            if let obs = resignKeyObserver {
                NotificationCenter.default.removeObserver(obs)
                resignKeyObserver = nil
            }
            if let obs = resignActiveObserver {
                NotificationCenter.default.removeObserver(obs)
                resignActiveObserver = nil
            }
            if let obs = screenChangeObserver {
                NotificationCenter.default.removeObserver(obs)
                screenChangeObserver = nil
            }
            if let obs = backingChangeObserver {
                NotificationCenter.default.removeObserver(obs)
                backingChangeObserver = nil
            }
            if let obs = screenParametersObserver {
                NotificationCenter.default.removeObserver(obs)
                screenParametersObserver = nil
            }
            if cursorHiddenByLock {
                CGAssociateMouseAndMouseCursorPosition(1)
                cursorHiddenByLock = false
                DispatchQueue.main.async {
                    NSCursor.unhide()
                }
            }
        }

        override var acceptsFirstResponder: Bool { true }
        override var isFlipped: Bool { true }

        override func viewDidMoveToWindow() {
            super.viewDidMoveToWindow()
            if let obs = resignKeyObserver {
                NotificationCenter.default.removeObserver(obs)
                resignKeyObserver = nil
            }
            if let obs = resignActiveObserver {
                NotificationCenter.default.removeObserver(obs)
                resignActiveObserver = nil
            }
            if let obs = screenChangeObserver {
                NotificationCenter.default.removeObserver(obs)
                screenChangeObserver = nil
            }
            if let obs = backingChangeObserver {
                NotificationCenter.default.removeObserver(obs)
                backingChangeObserver = nil
            }
            if let obs = screenParametersObserver {
                NotificationCenter.default.removeObserver(obs)
                screenParametersObserver = nil
            }

            guard let win = window else {
                forceUnlockMouseIfNeeded(notifyOwner: true)
                return
            }
            win.acceptsMouseMovedEvents = true
            win.makeFirstResponder(self)

            resignKeyObserver = NotificationCenter.default.addObserver(
                forName: NSWindow.didResignKeyNotification,
                object: win,
                queue: .main
            ) { [weak self] _ in
                Task { @MainActor [weak self] in
                    self?.forceUnlockMouseIfNeeded(notifyOwner: true)
                }
            }
            resignActiveObserver = NotificationCenter.default.addObserver(
                forName: NSApplication.didResignActiveNotification,
                object: nil,
                queue: .main
            ) { [weak self] _ in
                Task { @MainActor [weak self] in
                    self?.forceUnlockMouseIfNeeded(notifyOwner: true)
                }
            }
            screenChangeObserver = NotificationCenter.default.addObserver(
                forName: NSWindow.didChangeScreenNotification,
                object: win,
                queue: .main
            ) { [weak self] _ in
                Task { @MainActor [weak self] in
                    self?.syncWindowDisplayProperties()
                }
            }
            backingChangeObserver = NotificationCenter.default.addObserver(
                forName: NSWindow.didChangeBackingPropertiesNotification,
                object: win,
                queue: .main
            ) { [weak self] _ in
                Task { @MainActor [weak self] in
                    self?.syncWindowDisplayProperties()
                }
            }
            screenParametersObserver = NotificationCenter.default.addObserver(
                forName: NSApplication.didChangeScreenParametersNotification,
                object: nil,
                queue: .main
            ) { [weak self] _ in
                Task { @MainActor [weak self] in
                    self?.syncWindowDisplayProperties()
                }
            }
            syncWindowDisplayProperties()
        }

        override func viewDidChangeBackingProperties() {
            super.viewDidChangeBackingProperties()
            syncWindowDisplayProperties()
        }

        private func syncWindowDisplayProperties() {
            let rawScale = window?.backingScaleFactor ?? 0
            let scale = rawScale > 0
                ? rawScale
                : (window?.screen?.backingScaleFactor ?? NSScreen.main?.backingScaleFactor ?? 1.0)
            let maxHz: Int
            if #available(macOS 12.0, *) {
                maxHz = max(30, window?.screen?.maximumFramesPerSecond ?? NSScreen.main?.maximumFramesPerSecond ?? 60)
            } else {
                maxHz = 60
            }

            currentBackingScaleFactor = scale
            let scaleChanged = abs(scale - lastReportedBackingScaleFactor) > 0.001
            let hzChanged = maxHz != lastReportedScreenRefreshHz
            if scaleChanged || hzChanged {
                lastReportedBackingScaleFactor = scale
                lastReportedScreenRefreshHz = maxHz
            }

            CATransaction.begin()
            CATransaction.setDisableActions(true)
            controller.displayLayer.contentsScale = scale
            annotationHostLayer.contentsScale = scale
            CATransaction.commit()
            refreshAnnotationLayer()

            if scaleChanged || hzChanged {
                DispatchQueue.main.async { [weak self] in
                    self?.onDisplayPropertiesChanged?(scale, maxHz)
                }
            }
        }

        override func layout() {
            super.layout()
            let rawScale = window?.backingScaleFactor ?? 0
            let scale = rawScale > 0
                ? rawScale
                : (window?.screen?.backingScaleFactor ?? currentBackingScaleFactor)
            currentBackingScaleFactor = scale
            CATransaction.begin()
            CATransaction.setDisableActions(true)
            controller.displayLayer.frame = bounds
            annotationHostLayer.frame = bounds
            controller.displayLayer.contentsScale = scale
            annotationHostLayer.contentsScale = scale
            CATransaction.commit()
            refreshAnnotationLayer()
        }

        override func updateTrackingAreas() {
            super.updateTrackingAreas()
            if let existing = trackingArea {
                removeTrackingArea(existing)
            }
            let opts: NSTrackingArea.Options = [
                .mouseMoved,
                .mouseEnteredAndExited,
                .activeInKeyWindow,
                .inVisibleRect,
                .cursorUpdate,
            ]
            let area = NSTrackingArea(rect: bounds, options: opts, owner: self, userInfo: nil)
            addTrackingArea(area)
            trackingArea = area
        }

        override func resetCursorRects() {
            super.resetCursorRects()
            addCursorRect(bounds, cursor: effectiveCursor())
        }

        override func cursorUpdate(with event: NSEvent) {
            effectiveCursor().set()
        }

        func updateCursorState(shapeId: Int, visible: Bool) {
            let shapeChanged = (remoteShapeId != shapeId)
            remoteShapeId = shapeId

            if visible {
                pendingHideCursorTask?.cancel()
                pendingHideCursorTask = nil
                let visibilityChanged = !remoteCursorVisible
                remoteCursorVisible = true
                if shapeChanged || visibilityChanged {
                    window?.invalidateCursorRects(for: self)
                    if window?.isKeyWindow == true && !isMouseLocked {
                        effectiveCursor().set()
                    }
                }
                return
            }

            if isMouseLocked {
                pendingHideCursorTask?.cancel()
                pendingHideCursorTask = nil
                let visibilityChanged = remoteCursorVisible
                remoteCursorVisible = false
                if shapeChanged || visibilityChanged {
                    window?.invalidateCursorRects(for: self)
                }
                return
            }

            // Debounce transient `visible == false` packets in non-locked mode to avoid cursor flicker.
            if remoteCursorVisible && pendingHideCursorTask == nil {
                let delayNs = transientHideDebounceNs
                pendingHideCursorTask = Task { @MainActor [weak self] in
                    try? await Task.sleep(nanoseconds: delayNs)
                    guard !Task.isCancelled, let self else { return }
                    self.pendingHideCursorTask = nil
                    guard !self.isMouseLocked, self.remoteCursorVisible else { return }
                    self.remoteCursorVisible = false
                    self.window?.invalidateCursorRects(for: self)
                    if self.window?.isKeyWindow == true {
                        self.effectiveCursor().set()
                    }
                }
            }
            if shapeChanged && remoteCursorVisible {
                window?.invalidateCursorRects(for: self)
                if window?.isKeyWindow == true {
                    effectiveCursor().set()
                }
            }
        }

        func setMouseLocked(_ locked: Bool) {
            let effectiveLock = locked && inputEnabled && !annotateMode && (window?.isKeyWindow ?? false)
            if isMouseLocked == effectiveLock {
                return
            }
            isMouseLocked = effectiveLock
            if effectiveLock {
                if !cursorHiddenByLock {
                    CGAssociateMouseAndMouseCursorPosition(0)
                    NSCursor.hide()
                    cursorHiddenByLock = true
                }
            } else {
                if cursorHiddenByLock {
                    CGAssociateMouseAndMouseCursorPosition(1)
                    NSCursor.unhide()
                    cursorHiddenByLock = false
                }
                window?.invalidateCursorRects(for: self)
            }
        }

        private func forceUnlockMouseIfNeeded(notifyOwner: Bool) {
            let wasLocked = isMouseLocked || cursorHiddenByLock
            isMouseLocked = false
            if cursorHiddenByLock {
                CGAssociateMouseAndMouseCursorPosition(1)
                NSCursor.unhide()
                cursorHiddenByLock = false
            }
            if wasLocked && notifyOwner {
                DispatchQueue.main.async { [weak self] in
                    self?.onExitMouseLock?()
                }
            }
        }

        private func effectiveCursor() -> NSCursor {
            if annotateMode {
                return .crosshair
            }
            if !inputEnabled {
                return .arrow
            }
            if !remoteCursorVisible {
                return RemoteCursorCache.transparent
            }
            return RemoteCursorCache.cursor(forShapeId: remoteShapeId)
        }

        // MARK: - Viewport & Coordinate Projection

        private func videoContentRect() -> CGRect {
            let w = bounds.width
            let h = bounds.height
            guard w > 1, h > 1 else { return bounds }
            let aspect = max(0.2, controller.videoAspect)
            let viewAspect = w / h

            if scaleFill {
                // `.resizeAspectFill`: fills the entire view while keeping aspect ratio (crops overflow)
                if viewAspect > aspect {
                    let vh = w / aspect
                    return CGRect(x: 0, y: (h - vh) * 0.5, width: w, height: vh)
                } else {
                    let vw = h * aspect
                    return CGRect(x: (w - vw) * 0.5, y: 0, width: vw, height: h)
                }
            } else {
                // `.resizeAspect`: fits completely inside bounds (letterbox/pillarbox)
                if viewAspect > aspect {
                    let vw = h * aspect
                    return CGRect(x: (w - vw) * 0.5, y: 0, width: vw, height: h)
                } else {
                    let vh = w / aspect
                    return CGRect(x: 0, y: (h - vh) * 0.5, width: w, height: vh)
                }
            }
        }

        /// Projects a flipped view-space point onto normalized remote video coordinates `(0...1, 0...1)`.
        private func normalizedPoint(from event: NSEvent) -> (Float, Float)? {
            let pt = convert(event.locationInWindow, from: nil)
            let vidRect = videoContentRect()
            guard vidRect.width > 1, vidRect.height > 1 else { return nil }
            let nx = Float(((pt.x - vidRect.minX) / vidRect.width).clamped(to: 0...1))
            let ny = Float(((pt.y - vidRect.minY) / vidRect.height).clamped(to: 0...1))
            return (nx, ny)
        }

        // MARK: - Mouse & Annotation Input

        private func handlePointerMove(_ event: NSEvent) {
            if annotateMode {
                if event.type == .leftMouseDragged, let (nx, ny) = normalizedPoint(from: event) {
                    appendActiveAnnotationPoint(CGPoint(x: CGFloat(nx), y: CGFloat(ny)))
                }
                return
            }
            guard inputEnabled else { return }
            if isMouseLocked {
                let dx = Int32(event.deltaX.rounded())
                let dy = Int32(event.deltaY.rounded())
                if dx != 0 || dy != 0 {
                    bridge?.sendMouseRel(dx: dx, dy: dy)
                }
            } else if let (nx, ny) = normalizedPoint(from: event) {
                bridge?.sendMouseAbs(x: nx, y: ny)
            }
        }

        override func mouseMoved(with event: NSEvent) {
            handlePointerMove(event)
        }

        override func mouseDragged(with event: NSEvent) {
            handlePointerMove(event)
        }

        override func rightMouseDragged(with event: NSEvent) {
            handlePointerMove(event)
        }

        override func otherMouseDragged(with event: NSEvent) {
            handlePointerMove(event)
        }

        override func mouseDown(with event: NSEvent) {
            window?.makeFirstResponder(self)
            if annotateMode {
                if let (nx, ny) = normalizedPoint(from: event) {
                    activeStrokePoints = [CGPoint(x: CGFloat(nx), y: CGFloat(ny))]
                    refreshAnnotationLayer()
                }
                return
            }
            guard inputEnabled else { return }
            if !isMouseLocked, let (nx, ny) = normalizedPoint(from: event) {
                bridge?.sendMouseAbs(x: nx, y: ny)
            }
            bridge?.sendMouseButton(1, pressed: true)
        }

        override func mouseUp(with event: NSEvent) {
            if annotateMode {
                if let (nx, ny) = normalizedPoint(from: event) {
                    appendActiveAnnotationPoint(CGPoint(x: CGFloat(nx), y: CGFloat(ny)))
                }
                let finished = activeStrokePoints
                activeStrokePoints.removeAll()
                refreshAnnotationLayer()
                if !finished.isEmpty {
                    onCompleteAnnotationStroke?(finished)
                }
                return
            }
            guard inputEnabled else { return }
            if !isMouseLocked, let (nx, ny) = normalizedPoint(from: event) {
                bridge?.sendMouseAbs(x: nx, y: ny)
            }
            bridge?.sendMouseButton(1, pressed: false)
        }

        override func rightMouseDown(with event: NSEvent) {
            window?.makeFirstResponder(self)
            guard !annotateMode, inputEnabled else { return }
            if !isMouseLocked, let (nx, ny) = normalizedPoint(from: event) {
                bridge?.sendMouseAbs(x: nx, y: ny)
            }
            bridge?.sendMouseButton(2, pressed: true)
        }

        override func rightMouseUp(with event: NSEvent) {
            guard !annotateMode, inputEnabled else { return }
            if !isMouseLocked, let (nx, ny) = normalizedPoint(from: event) {
                bridge?.sendMouseAbs(x: nx, y: ny)
            }
            bridge?.sendMouseButton(2, pressed: false)
        }

        override func otherMouseDown(with event: NSEvent) {
            window?.makeFirstResponder(self)
            guard !annotateMode, inputEnabled else { return }
            if !isMouseLocked, let (nx, ny) = normalizedPoint(from: event) {
                bridge?.sendMouseAbs(x: nx, y: ny)
            }
            let btn = mapOtherButton(event.buttonNumber)
            if btn > 0 { bridge?.sendMouseButton(btn, pressed: true) }
        }

        override func otherMouseUp(with event: NSEvent) {
            guard !annotateMode, inputEnabled else { return }
            if !isMouseLocked, let (nx, ny) = normalizedPoint(from: event) {
                bridge?.sendMouseAbs(x: nx, y: ny)
            }
            let btn = mapOtherButton(event.buttonNumber)
            if btn > 0 { bridge?.sendMouseButton(btn, pressed: false) }
        }

        private func mapOtherButton(_ buttonNumber: Int) -> UInt32 {
            switch buttonNumber {
            case 2: return 3 // middle
            case 3: return 4 // X1 / back
            case 4: return 5 // X2 / forward
            default: return 0
            }
        }

        override func scrollWheel(with event: NSEvent) {
            guard !annotateMode, inputEnabled else { return }
            if !isMouseLocked, let (nx, ny) = normalizedPoint(from: event) {
                bridge?.sendMouseAbs(x: nx, y: ny)
            }
            let scale: CGFloat = event.hasPreciseScrollingDeltas ? 4.0 : 120.0
            let dx = Int32((event.scrollingDeltaX * scale).rounded())
            let dy = Int32((event.scrollingDeltaY * scale).rounded())
            if dx != 0 || dy != 0 {
                bridge?.sendMouseWheel(dx: dx, dy: dy)
            }
        }

        // MARK: - Annotation Overlay Rendering

        private func appendActiveAnnotationPoint(_ pt: CGPoint) {
            if let last = activeStrokePoints.last {
                let dist = hypot(pt.x - last.x, pt.y - last.y)
                if dist < 0.0025 { return }
            }
            if activeStrokePoints.count < 256 {
                activeStrokePoints.append(pt)
                refreshAnnotationLayer()
            }
        }

        private func refreshAnnotationLayer() {
            CATransaction.begin()
            CATransaction.setDisableActions(true)
            annotationHostLayer.sublayers?.forEach { $0.removeFromSuperlayer() }
            let vidRect = videoContentRect()
            guard vidRect.width > 1, vidRect.height > 1 else {
                CATransaction.commit()
                return
            }

            for stroke in completedStrokes {
                addStrokeSublayer(points: stroke.points, colorArgb: stroke.colorArgb, thickness: stroke.thickness, in: vidRect)
            }
            if !activeStrokePoints.isEmpty {
                addStrokeSublayer(points: activeStrokePoints, colorArgb: annotationColorArgb, thickness: annotationThickness, in: vidRect)
            }
            CATransaction.commit()
        }

        private func addStrokeSublayer(points: [CGPoint], colorArgb: UInt32, thickness: Float, in vidRect: CGRect) {
            guard !points.isEmpty else { return }
            let nsColor = nsColorFromArgb(colorArgb)
            let shape = CAShapeLayer()
            shape.frame = bounds
            shape.contentsScale = currentBackingScaleFactor
            shape.fillColor = points.count == 1 ? nsColor.cgColor : nil
            shape.strokeColor = nsColor.cgColor
            shape.lineWidth = CGFloat(max(1.5, min(20.0, thickness)))
            shape.lineCap = .round
            shape.lineJoin = .round

            let path = CGMutablePath()
            if points.count == 1 {
                let cx = vidRect.minX + points[0].x * vidRect.width
                let cy = vidRect.minY + points[0].y * vidRect.height
                let r = shape.lineWidth * 0.5
                path.addEllipse(in: CGRect(x: cx - r, y: cy - r, width: r * 2, height: r * 2))
            } else {
                for (idx, pt) in points.enumerated() {
                    let px = vidRect.minX + pt.x * vidRect.width
                    let py = vidRect.minY + pt.y * vidRect.height
                    if idx == 0 {
                        path.move(to: CGPoint(x: px, y: py))
                    } else {
                        path.addLine(to: CGPoint(x: px, y: py))
                    }
                }
            }
            shape.path = path
            annotationHostLayer.addSublayer(shape)
        }

        private func nsColorFromArgb(_ argb: UInt32) -> NSColor {
            let a = CGFloat((argb >> 24) & 0xFF) / 255.0
            let r = CGFloat((argb >> 16) & 0xFF) / 255.0
            let g = CGFloat((argb >> 8) & 0xFF) / 255.0
            let b = CGFloat(argb & 0xFF) / 255.0
            return NSColor(srgbRed: r, green: g, blue: b, alpha: a > 0 ? a : 1.0)
        }

        // MARK: - Keyboard & NSTextInputClient (IME Passthrough)

        override func keyDown(with event: NSEvent) {
            if isMouseLocked && Int(event.keyCode) == kVK_Escape {
                forceUnlockMouseIfNeeded(notifyOwner: true)
                return
            }

            guard inputEnabled else { return }

            let mods = event.modifierFlags.intersection(.deviceIndependentFlagsMask)
            let hasShortcutModifier = mods.contains(.command) || mods.contains(.control) || mods.contains(.option)

            if !isMouseLocked && !hasShortcutModifier && (hasMarkedText() || !Self.isNonTextKey(event.keyCode)) {
                imeConsumedCurrentKey = false
                imeWasComposing = hasMarkedText()
                interpretKeyEvents([event])
                if imeConsumedCurrentKey {
                    suppressedKeyUpCodes.insert(event.keyCode)
                    return
                }
            }

            let vk = MacKeyCodeMap.windowsVK(fromMacKeyCode: event.keyCode, mapCommandToCtrl: mapCommandToCtrl, keyMapping: keyMapping)
            if vk != 0 {
                bridge?.sendKey(vk: vk, scan: UInt32(event.keyCode), pressed: true)
            }
        }

        override func keyUp(with event: NSEvent) {
            if suppressedKeyUpCodes.remove(event.keyCode) != nil {
                return
            }
            guard inputEnabled else { return }
            let vk = MacKeyCodeMap.windowsVK(fromMacKeyCode: event.keyCode, mapCommandToCtrl: mapCommandToCtrl, keyMapping: keyMapping)
            if vk != 0 {
                bridge?.sendKey(vk: vk, scan: UInt32(event.keyCode), pressed: false)
            }
        }

        override func flagsChanged(with event: NSEvent) {
            let flags = event.modifierFlags.intersection(.deviceIndependentFlagsMask)
            if isMouseLocked
                && flags.contains(.control)
                && flags.contains(.option)
                && flags.contains(.shift) {
                forceUnlockMouseIfNeeded(notifyOwner: true)
                lastModifierFlags = flags
                return
            }

            guard inputEnabled else { return }
            let code = Int(event.keyCode)
            let pressed: Bool
            switch code {
            case kVK_Shift, kVK_RightShift:
                pressed = flags.contains(.shift)
            case kVK_Control, kVK_RightControl:
                pressed = flags.contains(.control)
            case kVK_Option, kVK_RightOption:
                pressed = flags.contains(.option)
            case kVK_Command, kVK_RightCommand:
                pressed = flags.contains(.command)
            case kVK_CapsLock:
                pressed = flags.contains(.capsLock)
            default:
                lastModifierFlags = flags
                return
            }
            lastModifierFlags = flags
            let vk = MacKeyCodeMap.windowsVK(fromMacKeyCode: event.keyCode, mapCommandToCtrl: mapCommandToCtrl, keyMapping: keyMapping)
            if vk != 0 {
                bridge?.sendKey(vk: vk, scan: UInt32(event.keyCode), pressed: pressed)
            }
        }

        override func resignFirstResponder() -> Bool {
            forceUnlockMouseIfNeeded(notifyOwner: true)
            bridge?.sendHostCommand(action: QLINK_HOST_ACTION_RELEASE_ALL_INPUT, enabled: true)
            return super.resignFirstResponder()
        }

        // MARK: NSTextInputClient

        func insertText(_ string: Any, replacementRange: NSRange) {
            let text: String
            if let attr = string as? NSAttributedString {
                text = attr.string
            } else if let str = string as? String {
                text = str
            } else {
                return
            }

            unmarkText()
            guard !text.isEmpty else { return }

            let hasNonAscii = text.unicodeScalars.contains { $0.value > 0x7F }
            if imeWasComposing || hasNonAscii || text.count > 1 {
                bridge?.sendText(text)
                imeConsumedCurrentKey = true
            }
        }

        func setMarkedText(_ string: Any, selectedRange: NSRange, replacementRange: NSRange) {
            let text: String
            if let attr = string as? NSAttributedString {
                text = attr.string
            } else if let str = string as? String {
                text = str
            } else {
                text = ""
            }
            markedTextStorage = NSMutableAttributedString(string: text)
            let len = markedTextStorage.length
            imeMarkedRange = len > 0 ? NSRange(location: 0, length: len) : NSRange(location: NSNotFound, length: 0)
            imeSelectedRange = NSRange(location: min(selectedRange.location, len), length: min(selectedRange.length, max(0, len - min(selectedRange.location, len))))
            imeConsumedCurrentKey = true
        }

        func unmarkText() {
            markedTextStorage = NSMutableAttributedString()
            imeMarkedRange = NSRange(location: NSNotFound, length: 0)
            imeSelectedRange = NSRange(location: 0, length: 0)
        }

        func selectedRange() -> NSRange {
            imeSelectedRange
        }

        func markedRange() -> NSRange {
            imeMarkedRange
        }

        func hasMarkedText() -> Bool {
            imeMarkedRange.location != NSNotFound && imeMarkedRange.length > 0
        }

        func attributedSubstring(forProposedRange range: NSRange, actualRange: NSRangePointer?) -> NSAttributedString? {
            nil
        }

        func validAttributesForMarkedText() -> [NSAttributedString.Key] {
            []
        }

        func firstRect(forCharacterRange range: NSRange, actualRange: NSRangePointer?) -> NSRect {
            guard let win = window else { return .zero }
            let vid = videoContentRect()
            let localPt = NSPoint(x: vid.midX, y: vid.maxY - 40)
            let winPt = convert(localPt, to: nil)
            let screenRect = win.convertToScreen(NSRect(origin: winPt, size: NSSize(width: 1, height: 20)))
            return screenRect
        }

        func characterIndex(for point: NSPoint) -> Int {
            0
        }

        override func doCommand(by selector: Selector) {
            // Leave navigation/command keys unhandled by IME so keyDown forwards exact Windows VK codes.
        }

        private static func isNonTextKey(_ keyCode: UInt16) -> Bool {
            switch Int(keyCode) {
            case kVK_Return, kVK_Tab, kVK_Delete, kVK_ForwardDelete, kVK_Escape,
                 kVK_LeftArrow, kVK_RightArrow, kVK_UpArrow, kVK_DownArrow,
                 kVK_Home, kVK_End, kVK_PageUp, kVK_PageDown, kVK_Help,
                 kVK_F1, kVK_F2, kVK_F3, kVK_F4, kVK_F5, kVK_F6,
                 kVK_F7, kVK_F8, kVK_F9, kVK_F10, kVK_F11, kVK_F12,
                 kVK_F13, kVK_F14, kVK_F15, kVK_F16, kVK_F17, kVK_F18, kVK_F19, kVK_F20:
                return true
            default:
                return false
            }
        }
    }
}

// MARK: - 13 Remote Cursor Shapes Cache

private enum RemoteCursorCache {
    static let transparent: NSCursor = {
        let img = NSImage(size: NSSize(width: 1, height: 1))
        img.lockFocus()
        NSColor.clear.set()
        NSRect(x: 0, y: 0, width: 1, height: 1).fill()
        img.unlockFocus()
        return NSCursor(image: img, hotSpot: .zero)
    }()

    static let waitSpinner: NSCursor = makeVectorCursor(size: 20, hotSpot: NSPoint(x: 10, y: 10)) { ctx in
        ctx.setStrokeColor(NSColor.white.withAlphaComponent(0.35).cgColor)
        ctx.setLineWidth(2.2)
        ctx.strokeEllipse(in: CGRect(x: 3, y: 3, width: 14, height: 14))
        ctx.setStrokeColor(NSColor(srgbRed: 0.04, green: 0.52, blue: 1.0, alpha: 0.98).cgColor)
        ctx.setLineCap(.round)
        ctx.addArc(center: CGPoint(x: 10, y: 10), radius: 7, startAngle: -.pi * 0.5, endAngle: .pi * 0.85, clockwise: false)
        ctx.strokePath()
    }

    static let appStarting: NSCursor = makeVectorCursor(size: 24, hotSpot: NSPoint(x: 2, y: 2)) { ctx in
        // Mini arrow at top-left
        let arrow = CGMutablePath()
        arrow.move(to: CGPoint(x: 2, y: 22))
        arrow.addLine(to: CGPoint(x: 2, y: 10))
        arrow.addLine(to: CGPoint(x: 5, y: 13))
        arrow.addLine(to: CGPoint(x: 7.5, y: 8.5))
        arrow.addLine(to: CGPoint(x: 9.2, y: 9.3))
        arrow.addLine(to: CGPoint(x: 6.7, y: 13.8))
        arrow.addLine(to: CGPoint(x: 11, y: 13.8))
        arrow.closeSubpath()
        ctx.addPath(arrow)
        ctx.setFillColor(NSColor.white.cgColor)
        ctx.setStrokeColor(NSColor.black.cgColor)
        ctx.setLineWidth(1.0)
        ctx.drawPath(using: .fillStroke)

        // Spinner at bottom-right
        ctx.setStrokeColor(NSColor(srgbRed: 0.04, green: 0.52, blue: 1.0, alpha: 0.98).cgColor)
        ctx.setLineWidth(1.8)
        ctx.addArc(center: CGPoint(x: 16.5, y: 7), radius: 4.5, startAngle: 0, endAngle: .pi * 1.4, clockwise: false)
        ctx.strokePath()
    }

    static let sizeNWSE: NSCursor = makeVectorCursor(size: 20, hotSpot: NSPoint(x: 10, y: 10)) { ctx in
        drawDoubleArrow(ctx: ctx, p1: CGPoint(x: 4, y: 16), p2: CGPoint(x: 16, y: 4))
    }

    static let sizeNESW: NSCursor = makeVectorCursor(size: 20, hotSpot: NSPoint(x: 10, y: 10)) { ctx in
        drawDoubleArrow(ctx: ctx, p1: CGPoint(x: 4, y: 4), p2: CGPoint(x: 16, y: 16))
    }

    static let sizeAll: NSCursor = makeVectorCursor(size: 22, hotSpot: NSPoint(x: 11, y: 11)) { ctx in
        drawDoubleArrow(ctx: ctx, p1: CGPoint(x: 3, y: 11), p2: CGPoint(x: 19, y: 11))
        drawDoubleArrow(ctx: ctx, p1: CGPoint(x: 11, y: 3), p2: CGPoint(x: 11, y: 19))
    }

    static func cursor(forShapeId id: Int) -> NSCursor {
        switch id {
        case 0: return .arrow
        case 1: return .iBeam
        case 2: return .pointingHand
        case 3: return waitSpinner
        case 4: return .crosshair
        case 5: return .resizeUpDown
        case 6: return .resizeLeftRight
        case 7: return sizeNWSE
        case 8: return sizeNESW
        case 9: return sizeAll
        case 10: return .operationNotAllowed
        case 11: return appStarting
        case 12: return .openHand
        default: return .arrow
        }
    }

    private static func makeVectorCursor(size: CGFloat, hotSpot: NSPoint, draw: (CGContext) -> Void) -> NSCursor {
        let img = NSImage(size: NSSize(width: size, height: size))
        img.lockFocus()
        if let ctx = NSGraphicsContext.current?.cgContext {
            draw(ctx)
        }
        img.unlockFocus()
        return NSCursor(image: img, hotSpot: hotSpot)
    }

    private static func drawDoubleArrow(ctx: CGContext, p1: CGPoint, p2: CGPoint) {
        let dx = p2.x - p1.x
        let dy = p2.y - p1.y
        let len = max(1, hypot(dx, dy))
        let ux = dx / len
        let uy = dy / len
        let px = -uy
        let py = ux
        let tip: CGFloat = 3.8

        func strokePass(color: NSColor, width: CGFloat) {
            ctx.setStrokeColor(color.cgColor)
            ctx.setLineWidth(width)
            ctx.setLineCap(.round)
            ctx.setLineJoin(.round)
            ctx.move(to: p1)
            ctx.addLine(to: p2)
            ctx.move(to: CGPoint(x: p1.x + ux * tip + px * tip * 0.7, y: p1.y + uy * tip + py * tip * 0.7))
            ctx.addLine(to: p1)
            ctx.addLine(to: CGPoint(x: p1.x + ux * tip - px * tip * 0.7, y: p1.y + uy * tip - py * tip * 0.7))
            ctx.move(to: CGPoint(x: p2.x - ux * tip + px * tip * 0.7, y: p2.y - uy * tip + py * tip * 0.7))
            ctx.addLine(to: p2)
            ctx.addLine(to: CGPoint(x: p2.x - ux * tip - px * tip * 0.7, y: p2.y - uy * tip - py * tip * 0.7))
            ctx.strokePath()
        }

        strokePass(color: .white.withAlphaComponent(0.92), width: 3.0)
        strokePass(color: .black.withAlphaComponent(0.92), width: 1.4)
    }
}

private extension Comparable {
    func clamped(to range: ClosedRange<Self>) -> Self {
        min(max(self, range.lowerBound), range.upperBound)
    }
}
#endif
