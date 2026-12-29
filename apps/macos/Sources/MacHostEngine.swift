#if os(macOS)
import AppKit
import ApplicationServices
import AVFoundation
import CoreGraphics
import CoreMedia
import Foundation
import QlinkCore
import ScreenCaptureKit
import VideoToolbox

enum MacHostDiagLog {
    private static let lock = NSLock()
    private static let logURL: URL = {
        let caches = FileManager.default.urls(for: .cachesDirectory, in: .userDomainMask).first
            ?? URL(fileURLWithPath: NSTemporaryDirectory())
        let dir = caches.appendingPathComponent("io.qlink.macos", isDirectory: true)
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        return dir.appendingPathComponent("host-diag.log")
    }()

    static func write(_ msg: String) {
        lock.lock()
        defer { lock.unlock() }
        let df = ISO8601DateFormatter()
        let line = "[\(df.string(from: Date()))] \(msg)\n"
        guard let data = line.data(using: .utf8) else { return }
        if let attrs = try? FileManager.default.attributesOfItem(atPath: logURL.path),
           let size = attrs[.size] as? UInt64, size > 128 * 1024 {
            try? FileManager.default.removeItem(at: logURL)
        }
        if FileManager.default.fileExists(atPath: logURL.path),
           let fh = try? FileHandle(forWritingTo: logURL) {
            fh.seekToEndOfFile()
            fh.write(data)
            try? fh.close()
        } else {
            try? data.write(to: logURL, options: .atomic)
        }
    }
}

struct MacDisplayDescriptor: Codable, Identifiable, Equatable {
    let index: UInt32
    let device_name: String
    let friendly_name: String
    let width: UInt32
    let height: UInt32
    let refresh_hz: UInt32
    let scale_pct: UInt32
    let is_primary: Bool
    var is_virtual: Bool = false
    var native_width: UInt32? = nil
    var native_height: UInt32? = nil
    var supported_modes: [String]? = nil
    var id: UInt32 { index }
}

struct PendingIncomingRequest: Identifiable, Equatable {
    let sessionId: String
    let viewerName: String
    let viewerPlatform: String
    let sameAccount: Bool
    var id: String { sessionId }
}

/// Hardware VideoToolbox real-time low-latency H.264 / HEVC encoder producing Annex-B byte streams
/// ready for `qlink_host_push_video_nalu_v2`.
final class MacVideoToolboxEncoder {
    private var session: VTCompressionSession?
    private var width: Int32 = 0
    private var height: Int32 = 0
    private var codecType: CMVideoCodecType = kCMVideoCodecType_H264
    private var bitrateKbps: UInt32 = 12_000
    private var fps: UInt32 = 60
    private var preferSoftwareEncoder: Bool = false
    private var forceNextKeyframe: Bool = true
    private var lastIdrEmittedAt: CFAbsoluteTime = 0
    private let lock = NSLock()
    private let onEncodedFrame: (
        _ codec: UInt8,
        _ keyframe: Bool,
        _ rtpTs90k: UInt32,
        _ capDelta10us: UInt16,
        _ encDelta10us: UInt16,
        _ annexB: Data
    ) -> Void
    var onActiveCodecChanged: ((String) -> Void)?

    init(
        onEncodedFrame: @escaping (
            _ codec: UInt8,
            _ keyframe: Bool,
            _ rtpTs90k: UInt32,
            _ capDelta10us: UInt16,
            _ encDelta10us: UInt16,
            _ annexB: Data
        ) -> Void
    ) {
        self.onEncodedFrame = onEncodedFrame
    }

    deinit {
        invalidate()
    }

    var isHevc: Bool {
        lock.lock()
        defer { lock.unlock() }
        return codecType == kCMVideoCodecType_HEVC
    }

    func configure(useHevc: Bool, bitrateKbps: UInt32, fps: UInt32, preferSoftware: Bool = false) {
        lock.lock()
        let nextCodec: CMVideoCodecType = (useHevc && !preferSoftware)
            ? kCMVideoCodecType_HEVC
            : kCMVideoCodecType_H264
        let codecChanged = (nextCodec != codecType) || (preferSoftware != preferSoftwareEncoder)
        codecType = nextCodec
        preferSoftwareEncoder = preferSoftware
        self.bitrateKbps = max(800, min(60_000, bitrateKbps))
        self.fps = max(15, min(144, fps))
        if codecChanged {
            tearDownLocked()
        } else if let s = session {
            applyDynamicRatesLocked(s)
        }
        lock.unlock()
    }

    var isKeyframePending: Bool {
        lock.lock()
        defer { lock.unlock() }
        return forceNextKeyframe
    }

    /// Coalesces IDR requests: returns false when an IDR is already pending (unless `retriggerIfPending`
    /// is true to re-encode a static frame) or one was just emitted (<450ms ago), preventing IDR storms.
    @discardableResult
    func requestKeyframe(retriggerIfPending: Bool = false) -> Bool {
        lock.lock()
        defer { lock.unlock() }
        let now = CFAbsoluteTimeGetCurrent()
        if lastIdrEmittedAt > 0 && now - lastIdrEmittedAt < 0.45 { return false }
        if forceNextKeyframe { return retriggerIfPending }
        forceNextKeyframe = true
        return true
    }

    func invalidate() {
        lock.lock()
        tearDownLocked()
        lock.unlock()
    }

    /// Pre-warms `VTCompressionSession` before `SCStream.startCapture()` so frame #1 doesn't stall `videoQueue`.
    func prepare(width: Int32, height: Int32) {
        guard width >= 64, height >= 64 else { return }
        lock.lock()
        if session == nil || self.width != width || self.height != height {
            rebuildSessionLocked(width: width, height: height)
        }
        lock.unlock()
    }

    func encode(pixelBuffer: CVPixelBuffer, pts: CMTime, capDelta10us: UInt16 = 0) {
        let w = Int32(CVPixelBufferGetWidth(pixelBuffer))
        let h = Int32(CVPixelBufferGetHeight(pixelBuffer))
        guard w >= 64, h >= 64 else { return }

        lock.lock()
        if session == nil || width != w || height != h {
            rebuildSessionLocked(width: w, height: h)
        }
        guard let s = session else {
            lock.unlock()
            return
        }
        let needIdr = forceNextKeyframe
        forceNextKeyframe = false
        if needIdr { lastIdrEmittedAt = CFAbsoluteTimeGetCurrent() }
        let curFps = fps
        lock.unlock()

        var frameProps: CFDictionary?
        if needIdr {
            frameProps = [kVTEncodeFrameOptionKey_ForceKeyFrame: true] as CFDictionary
        }
        let duration = CMTime(value: 1, timescale: Int32(max(15, curFps)))
        let encodeStartNs = DispatchTime.now().uptimeNanoseconds
        let status = VTCompressionSessionEncodeFrame(
            s,
            imageBuffer: pixelBuffer,
            presentationTimeStamp: pts,
            duration: duration,
            frameProperties: frameProps,
            infoFlagsOut: nil
        ) { [weak self] status, _, sampleBuffer in
            guard status == noErr, let self, let sampleBuffer else {
                if status != noErr {
                    MacHostDiagLog.write("VTCompressionSessionEncodeFrame async err=\(status)")
                }
                return
            }
            let doneNs = DispatchTime.now().uptimeNanoseconds
            let enc10us = UInt16(min(65_535, doneNs >= encodeStartNs ? (doneNs - encodeStartNs) / 10_000 : 0))
            self.handleEncodedSampleBuffer(sampleBuffer, capDelta10us: capDelta10us, encDelta10us: enc10us)
        }
        if status != noErr {
            MacHostDiagLog.write("VTCompressionSessionEncodeFrame sync err=\(status)")
            lock.lock()
            forceNextKeyframe = true
            lock.unlock()
        }
    }

    private func tearDownLocked() {
        if let s = session {
            VTCompressionSessionCompleteFrames(s, untilPresentationTimeStamp: .invalid)
            VTCompressionSessionInvalidate(s)
            session = nil
        }
        width = 0
        height = 0
        forceNextKeyframe = true
    }

    private func rebuildSessionLocked(width: Int32, height: Int32) {
        tearDownLocked()
        var newSession: VTCompressionSession?
        var activeCodec = codecType
        var status: OSStatus = -1

        if activeCodec == kCMVideoCodecType_HEVC && !preferSoftwareEncoder {
            // Strictly require HW HEVC encoder so Intel/AMD Macs without HW HEVC never fall into slow SW x265.
            let hevcHwSpec: [String: Any] = [
                kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder as String: true,
                kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder as String: true,
            ]
            status = VTCompressionSessionCreate(
                allocator: kCFAllocatorDefault,
                width: width,
                height: height,
                codecType: kCMVideoCodecType_HEVC,
                encoderSpecification: hevcHwSpec as CFDictionary,
                imageBufferAttributes: nil,
                compressedDataAllocator: nil,
                outputCallback: nil,
                refcon: nil,
                compressionSessionOut: &newSession
            )
            if status != noErr || newSession == nil {
                MacHostDiagLog.write("HW HEVC encode unavailable (status=\(status)), falling back to HW H.264")
                newSession = nil
                activeCodec = kCMVideoCodecType_H264
            }
        }

        if newSession == nil {
            let h264Spec: [String: Any] = preferSoftwareEncoder
                ? [kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder as String: false]
                : [
                    kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder as String: true,
                    kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder as String: true,
                ]
            status = VTCompressionSessionCreate(
                allocator: kCFAllocatorDefault,
                width: width,
                height: height,
                codecType: kCMVideoCodecType_H264,
                encoderSpecification: h264Spec as CFDictionary,
                imageBufferAttributes: nil,
                compressedDataAllocator: nil,
                outputCallback: nil,
                refcon: nil,
                compressionSessionOut: &newSession
            )
            if status != noErr || newSession == nil {
                newSession = nil
                status = VTCompressionSessionCreate(
                    allocator: kCFAllocatorDefault,
                    width: width,
                    height: height,
                    codecType: kCMVideoCodecType_H264,
                    encoderSpecification: nil,
                    imageBufferAttributes: nil,
                    compressedDataAllocator: nil,
                    outputCallback: nil,
                    refcon: nil,
                    compressionSessionOut: &newSession
                )
            }
            if status == noErr {
                activeCodec = kCMVideoCodecType_H264
            }
        }

        guard status == noErr, let s = newSession else {
            MacHostDiagLog.write("VTCompressionSessionCreate failed status=\(status) w=\(width) h=\(height) sw=\(preferSoftwareEncoder)")
            return
        }

        codecType = activeCodec
        VTSessionSetProperty(s, key: kVTCompressionPropertyKey_RealTime, value: kCFBooleanTrue)
        VTSessionSetProperty(s, key: kVTCompressionPropertyKey_AllowFrameReordering, value: kCFBooleanFalse)
        // 零帧延迟队列：确保 VideoToolbox 立即吐出已编码帧以匹配端到端低延迟门禁
        VTSessionSetProperty(s, key: kVTCompressionPropertyKey_MaxFrameDelayCount, value: NSNumber(value: 0))
        VTSessionSetProperty(s, key: kVTCompressionPropertyKey_PrioritizeEncodingSpeedOverQuality, value: kCFBooleanTrue)
        VTSessionSetProperty(s, key: kVTCompressionPropertyKey_MaxKeyFrameIntervalDuration, value: NSNumber(value: 4.0))
        if activeCodec == kCMVideoCodecType_H264 {
            VTSessionSetProperty(s, key: kVTCompressionPropertyKey_ProfileLevel, value: kVTProfileLevel_H264_High_AutoLevel)
            VTSessionSetProperty(s, key: kVTCompressionPropertyKey_H264EntropyMode, value: kVTH264EntropyMode_CABAC)
        } else {
            VTSessionSetProperty(s, key: kVTCompressionPropertyKey_ProfileLevel, value: kVTProfileLevel_HEVC_Main_AutoLevel)
        }
        applyDynamicRatesLocked(s)
        VTCompressionSessionPrepareToEncodeFrames(s)
        self.session = s
        self.width = width
        self.height = height
        self.forceNextKeyframe = true
        let codecName = activeCodec == kCMVideoCodecType_HEVC ? "hevc" : "h264"
        MacHostDiagLog.write("VT session ready \(width)x\(height) codec=\(codecName) br=\(bitrateKbps)kbps fps=\(fps) sw=\(preferSoftwareEncoder)")
        if let cb = onActiveCodecChanged {
            DispatchQueue.main.async { cb(codecName) }
        }
    }

    private func applyDynamicRatesLocked(_ s: VTCompressionSession) {
        let bps = Int(bitrateKbps) * 1000
        VTSessionSetProperty(s, key: kVTCompressionPropertyKey_AverageBitRate, value: NSNumber(value: bps))
        // 1.0s window with 1.35x burst headroom keeps 20-60 Mbps motion crisp while bounding IDR spikes.
        let oneSecBytes = max(128_000, (bps / 8) * 135 / 100)
        VTSessionSetProperty(s, key: kVTCompressionPropertyKey_DataRateLimits, value: [oneSecBytes, 1.0] as CFArray)
        VTSessionSetProperty(s, key: kVTCompressionPropertyKey_ExpectedFrameRate, value: NSNumber(value: Int(fps)))
        VTSessionSetProperty(s, key: kVTCompressionPropertyKey_MaxKeyFrameInterval, value: NSNumber(value: Int(fps) * 4))
    }

    private func handleEncodedSampleBuffer(
        _ sampleBuffer: CMSampleBuffer,
        capDelta10us: UInt16,
        encDelta10us: UInt16
    ) {
        guard let dataBuffer = CMSampleBufferGetDataBuffer(sampleBuffer) else { return }
        var isKeyframe = false
        if let attachments = CMSampleBufferGetSampleAttachmentsArray(sampleBuffer, createIfNecessary: false) as? [[CFString: Any]],
           let first = attachments.first {
            let notSync = (first[kCMSampleAttachmentKey_NotSync] as? Bool) ?? false
            isKeyframe = !notSync
        }

        let fmtDesc = CMSampleBufferGetFormatDescription(sampleBuffer)
        let subType = fmtDesc.map { CMFormatDescriptionGetMediaSubType($0) } ?? kCMVideoCodecType_H264
        let isHevc = (subType == kCMVideoCodecType_HEVC)
        let codecId: UInt8 = isHevc ? 2 : 1

        var annexB = Data()
        let startCode: [UInt8] = [0x00, 0x00, 0x00, 0x01]

        if isKeyframe, let fmtDesc {
            if isHevc {
                var paramCount: Int = 0
                CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(
                    fmtDesc, parameterSetIndex: 0, parameterSetPointerOut: nil,
                    parameterSetSizeOut: nil, parameterSetCountOut: &paramCount, nalUnitHeaderLengthOut: nil
                )
                for idx in 0..<paramCount {
                    var ptr: UnsafePointer<UInt8>?
                    var size: Int = 0
                    if CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(
                        fmtDesc, parameterSetIndex: idx, parameterSetPointerOut: &ptr,
                        parameterSetSizeOut: &size, parameterSetCountOut: nil, nalUnitHeaderLengthOut: nil
                    ) == noErr, let ptr, size > 0 {
                        annexB.append(contentsOf: startCode)
                        annexB.append(ptr, count: size)
                    }
                }
            } else {
                var paramCount: Int = 0
                CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
                    fmtDesc, parameterSetIndex: 0, parameterSetPointerOut: nil,
                    parameterSetSizeOut: nil, parameterSetCountOut: &paramCount, nalUnitHeaderLengthOut: nil
                )
                for idx in 0..<paramCount {
                    var ptr: UnsafePointer<UInt8>?
                    var size: Int = 0
                    if CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
                        fmtDesc, parameterSetIndex: idx, parameterSetPointerOut: &ptr,
                        parameterSetSizeOut: &size, parameterSetCountOut: nil, nalUnitHeaderLengthOut: nil
                    ) == noErr, let ptr, size > 0 {
                        annexB.append(contentsOf: startCode)
                        annexB.append(ptr, count: size)
                    }
                }
            }
        }

        var totalLength: Int = 0
        var rawPtr: UnsafeMutablePointer<Int8>?
        guard CMBlockBufferGetDataPointer(
            dataBuffer, atOffset: 0, lengthAtOffsetOut: nil,
            totalLengthOut: &totalLength, dataPointerOut: &rawPtr
        ) == kCMBlockBufferNoErr, let rawPtr, totalLength > 4 else { return }

        let u8Ptr = UnsafeRawPointer(rawPtr).assumingMemoryBound(to: UInt8.self)
        var offset = 0
        while offset + 4 <= totalLength {
            let nalLen = (Int(u8Ptr[offset]) << 24)
                | (Int(u8Ptr[offset + 1]) << 16)
                | (Int(u8Ptr[offset + 2]) << 8)
                | Int(u8Ptr[offset + 3])
            offset += 4
            guard nalLen > 0, offset + nalLen <= totalLength else { break }
            annexB.append(contentsOf: startCode)
            annexB.append(u8Ptr + offset, count: nalLen)
            offset += nalLen
        }
        guard !annexB.isEmpty else { return }

        let pts = CMSampleBufferGetPresentationTimeStamp(sampleBuffer)
        let seconds = pts.isNumeric ? max(0.0, CMTimeGetSeconds(pts)) : CFAbsoluteTimeGetCurrent()
        let rtpTs = UInt32((UInt64(seconds * 90_000.0)) & 0xFFFF_FFFF)
        onEncodedFrame(codecId, isKeyframe, rtpTs, capDelta10us, encDelta10us, annexB)
    }
}

/// CoreGraphics native mouse/keyboard/wheel/text injector for macOS Host.
final class MacInputInjector {
    private let lock = NSLock()
    private let eventSource: CGEventSource? = CGEventSource(stateID: .hidSystemState)
    private var displayBounds: CGRect = CGDisplayBounds(CGMainDisplayID())
    private var lastCursorPoint: CGPoint = CGEvent(source: nil)?.location ?? CGPoint(x: 100, y: 100)
    private var hasReceivedAbsMove: Bool = false
    private var loggedFirstInput: Bool = false
    private var pressedButtonsMask: UInt32 = 0
    private var activeModifierFlags: CGEventFlags = []
    private var pressedKeyCodes: Set<CGKeyCode> = []
    private var lastClickButton: Int32 = 0
    private var lastClickTime: CFAbsoluteTime = 0
    private var lastClickPoint: CGPoint = .zero
    private var currentClickState: Int64 = 1
    var mapCtrlToCommand: Bool = false

    func resetSessionDiagnostics() {
        lock.lock()
        loggedFirstInput = false
        hasReceivedAbsMove = false
        lock.unlock()
    }

    func updateDisplayBounds(displayID: CGDirectDisplayID) {
        let bounds = CGDisplayBounds(displayID)
        lock.lock()
        displayBounds = bounds
        lock.unlock()
    }

    func moveMouseAbs(nx: Float, ny: Float) {
        lock.lock()
        let b = displayBounds
        let pt = CGPoint(
            x: b.origin.x + CGFloat(min(1, max(0, nx))) * max(1, b.width - 1),
            y: b.origin.y + CGFloat(min(1, max(0, ny))) * max(1, b.height - 1)
        )
        lastCursorPoint = pt
        hasReceivedAbsMove = true
        let shouldLogFirst = !loggedFirstInput
        if shouldLogFirst { loggedFirstInput = true }
        let buttons = pressedButtonsMask
        let flags = activeModifierFlags
        let src = eventSource
        lock.unlock()
        if shouldLogFirst {
            MacHostDiagLog.write("first mouseAbs axTrusted=\(AXIsProcessTrusted()) pt=(\(Int(pt.x)),\(Int(pt.y))) bounds=\(b)")
        }

        let eventType: CGEventType
        let mouseBtn: CGMouseButton
        if (buttons & (1 << 1)) != 0 {
            eventType = .leftMouseDragged
            mouseBtn = .left
        } else if (buttons & (1 << 2)) != 0 {
            eventType = .rightMouseDragged
            mouseBtn = .right
        } else if (buttons & (1 << 3)) != 0 {
            eventType = .otherMouseDragged
            mouseBtn = .center
        } else {
            eventType = .mouseMoved
            mouseBtn = .left
        }
        if let ev = CGEvent(mouseEventSource: src, mouseType: eventType, mouseCursorPosition: pt, mouseButton: mouseBtn) {
            ev.flags = flags
            ev.post(tap: .cghidEventTap)
        }
    }

    func moveMouseRel(dx: Int32, dy: Int32) {
        lock.lock()
        let b = displayBounds
        let basePt: CGPoint
        if !hasReceivedAbsMove, let liveLoc = CGEvent(source: nil)?.location {
            basePt = liveLoc
        } else {
            basePt = lastCursorPoint
        }
        let pt = CGPoint(
            x: min(b.maxX - 1, max(b.minX, basePt.x + CGFloat(dx))),
            y: min(b.maxY - 1, max(b.minY, basePt.y + CGFloat(dy)))
        )
        lastCursorPoint = pt
        hasReceivedAbsMove = true
        let buttons = pressedButtonsMask
        let flags = activeModifierFlags
        let src = eventSource
        lock.unlock()

        let eventType: CGEventType
        let mouseBtn: CGMouseButton
        if (buttons & (1 << 1)) != 0 {
            eventType = .leftMouseDragged
            mouseBtn = .left
        } else if (buttons & (1 << 2)) != 0 {
            eventType = .rightMouseDragged
            mouseBtn = .right
        } else if (buttons & (1 << 3)) != 0 {
            eventType = .otherMouseDragged
            mouseBtn = .center
        } else {
            eventType = .mouseMoved
            mouseBtn = .left
        }

        if let ev = CGEvent(mouseEventSource: src, mouseType: eventType, mouseCursorPosition: pt, mouseButton: mouseBtn) {
            ev.setIntegerValueField(.mouseEventDeltaX, value: Int64(dx))
            ev.setIntegerValueField(.mouseEventDeltaY, value: Int64(dy))
            ev.flags = flags
            ev.post(tap: .cghidEventTap)
        }
    }

    func mouseButton(_ button: Int32, pressed: Bool) {
        let now = CFAbsoluteTimeGetCurrent()
        lock.lock()
        let pt = hasReceivedAbsMove ? lastCursorPoint : (CGEvent(source: nil)?.location ?? lastCursorPoint)
        lastCursorPoint = pt
        let flags = activeModifierFlags
        let src = eventSource
        if button >= 1 && button <= 5 {
            if pressed {
                pressedButtonsMask |= (1 << UInt32(button))
                let dist = hypot(pt.x - lastClickPoint.x, pt.y - lastClickPoint.y)
                if button == lastClickButton && (now - lastClickTime) <= 0.38 && dist <= 8.0 {
                    currentClickState = min(3, currentClickState + 1)
                } else {
                    currentClickState = 1
                }
                lastClickButton = button
                lastClickTime = now
                lastClickPoint = pt
            } else {
                pressedButtonsMask &= ~(1 << UInt32(button))
            }
        }
        let clickState = currentClickState
        lock.unlock()

        let (evType, cgBtn): (CGEventType, CGMouseButton)
        switch button {
        case 1:
            evType = pressed ? .leftMouseDown : .leftMouseUp
            cgBtn = .left
        case 2:
            evType = pressed ? .rightMouseDown : .rightMouseUp
            cgBtn = .right
        case 3:
            evType = pressed ? .otherMouseDown : .otherMouseUp
            cgBtn = .center
        default:
            evType = pressed ? .otherMouseDown : .otherMouseUp
            cgBtn = CGMouseButton(rawValue: UInt32(max(0, button - 1))) ?? .center
        }
        if let ev = CGEvent(mouseEventSource: src, mouseType: evType, mouseCursorPosition: pt, mouseButton: cgBtn) {
            ev.setIntegerValueField(.mouseEventClickState, value: clickState)
            ev.flags = flags
            ev.post(tap: .cghidEventTap)
        }
    }

    func mouseWheel(dx: Int32, dy: Int32) {
        let vy = Int32(max(-120, min(120, dy / 10)))
        let vx = Int32(max(-120, min(120, dx / 10)))
        let finalY = (vy == 0 && dy != 0) ? (dy > 0 ? 1 : -1) : vy
        let finalX = (vx == 0 && dx != 0) ? (dx > 0 ? 1 : -1) : vx
        if let ev = CGEvent(
            scrollWheelEvent2Source: nil,
            units: .pixel,
            wheelCount: 2,
            wheel1: finalY * 12,
            wheel2: finalX * 12,
            wheel3: 0
        ) {
            ev.post(tap: .cghidEventTap)
        }
    }

    func keyEvent(vk: UInt32, pressed: Bool) {
        let mapCmd = mapCtrlToCommand
        guard let keyCode = MacKeyCodeMap.macKeyCode(fromWindowsVK: vk, mapCtrlToCommand: mapCmd) else { return }

        lock.lock()
        if let modFlag = MacKeyCodeMap.modifierFlag(forWindowsVK: vk, mapCtrlToCommand: mapCmd) {
            if pressed {
                activeModifierFlags.insert(modFlag)
            } else {
                activeModifierFlags.remove(modFlag)
            }
        }
        if pressed {
            pressedKeyCodes.insert(keyCode)
        } else {
            pressedKeyCodes.remove(keyCode)
        }
        let flags = activeModifierFlags
        lock.unlock()

        if let ev = CGEvent(keyboardEventSource: nil, virtualKey: keyCode, keyDown: pressed) {
            ev.flags = flags
            ev.post(tap: .cghidEventTap)
        }
    }

    func injectText(_ text: String) {
        guard !text.isEmpty else { return }
        let utf16 = Array(text.utf16)
        utf16.withUnsafeBufferPointer { buf in
            guard let base = buf.baseAddress else { return }
            if let down = CGEvent(keyboardEventSource: nil, virtualKey: 0, keyDown: true) {
                down.keyboardSetUnicodeString(stringLength: utf16.count, unicodeString: base)
                down.post(tap: .cghidEventTap)
            }
            if let up = CGEvent(keyboardEventSource: nil, virtualKey: 0, keyDown: false) {
                up.keyboardSetUnicodeString(stringLength: utf16.count, unicodeString: base)
                up.post(tap: .cghidEventTap)
            }
        }
    }

    func releaseAllInputs() {
        lock.lock()
        let keys = pressedKeyCodes
        let buttons = pressedButtonsMask
        let pt = lastCursorPoint
        pressedKeyCodes.removeAll()
        pressedButtonsMask = 0
        activeModifierFlags = []
        lock.unlock()

        for kc in keys {
            if let ev = CGEvent(keyboardEventSource: nil, virtualKey: kc, keyDown: false) {
                ev.post(tap: .cghidEventTap)
            }
        }
        for b: Int32 in 1...3 where (buttons & (1 << UInt32(b))) != 0 {
            let evType: CGEventType = b == 1 ? .leftMouseUp : (b == 2 ? .rightMouseUp : .otherMouseUp)
            let cgBtn: CGMouseButton = b == 1 ? .left : (b == 2 ? .right : .center)
            if let ev = CGEvent(mouseEventSource: nil, mouseType: evType, mouseCursorPosition: pt, mouseButton: cgBtn) {
                ev.post(tap: .cghidEventTap)
            }
        }
    }
}

/// ScreenCaptureKit display & 48kHz stereo system-audio capture streamer for macOS Host.
/// Supports dynamic `SCContentFilter` exclusion of `MacPrivacyCurtainWindow`, cursor visibility toggling,
/// multi-display switching, and live capture resolution reconfiguration.
final class MacScreenCapturePipeline: NSObject, SCStreamOutput, SCStreamDelegate, @unchecked Sendable {
    private let videoQueue = DispatchQueue(label: "io.qlink.macos.host.video", qos: .userInteractive)
    private let audioQueue = DispatchQueue(label: "io.qlink.macos.host.audio", qos: .userInitiated)
    private var stream: SCStream?
    private let encoder: MacVideoToolboxEncoder
    private let onAudioPcm: (_ samples: [Int16]) -> Void
    // 使用同一把 stateLock 保护 _targetFps 与 _scalePct，消除 configureEncoder 与 updateLiveStreamConfig 并发读写竞态
    private var _targetFps: UInt32 = 60
    private var targetFps: UInt32 {
        get { stateLock.lock(); defer { stateLock.unlock() }; return _targetFps }
        set { stateLock.lock(); _targetFps = newValue; stateLock.unlock() }
    }
    private var captureAudio: Bool = true
    private let stateLock = NSLock()
    private var _showsCursor: Bool = true
    private var showsCursor: Bool {
        get { stateLock.lock(); defer { stateLock.unlock() }; return _showsCursor }
        set { stateLock.lock(); _showsCursor = newValue; stateLock.unlock() }
    }
    private var activeDisplayIndex: Int = 0
    private var currentDisplayID: CGDirectDisplayID = CGMainDisplayID()
    private var baseDisplayWidth: Int = 1920
    private var baseDisplayHeight: Int = 1080
    private var viewerMaxWidth: Int = 0
    private var viewerMaxHeight: Int = 0
    private var _scalePct: UInt32 = 100
    private var scalePct: UInt32 {
        get { stateLock.lock(); defer { stateLock.unlock() }; return _scalePct }
        set { stateLock.lock(); _scalePct = newValue; stateLock.unlock() }
    }
    private var currentWidth: UInt32 = 1920
    private var currentHeight: UInt32 = 1080
    // Track last config actually applied to `SCStream` so `configureEncoder` never suppresses live FPS updates.
    private var appliedStreamFps: UInt32 = 0
    private var appliedStreamWidth: UInt32 = 0
    private var appliedStreamHeight: UInt32 = 0
    private var appliedStreamCursor: Bool = true
    private var customCaptureSize: (width: Int, height: Int)? = nil
    private var excludedWindowIDs: Set<CGWindowID> = []
    private var audioScratch: [Int16] = []
    private var lastPixelBuffer: CVPixelBuffer? = nil
    private var lastFrameAt: CFAbsoluteTime = 0
    private var idleRefreshTimer: DispatchSourceTimer? = nil
    private var receivedScreenFrames: UInt64 = 0
    private var isCaptureDesired: Bool = false
    private var lastUseHevc: Bool = false
    private var lastBitrateKbps: UInt32 = 12_000
    private var lastPreferSoftware: Bool = false
    private var lastCaptureAudio: Bool = true
    private var lastAutoRestartAt: CFAbsoluteTime = 0
    private var autoRestartCount: Int = 0
    private var autoRestartTask: Task<Void, Never>? = nil

    var onCaptureDimensionsChanged: ((_ width: UInt32, _ height: UInt32, _ displayID: CGDirectDisplayID) -> Void)?
    var onStreamError: ((String) -> Void)?
    var onStreamRecovered: (([MacDisplayDescriptor]) -> Void)?
    var onActiveCodecChanged: ((String) -> Void)? {
        get { encoder.onActiveCodecChanged }
        set { encoder.onActiveCodecChanged = newValue }
    }

    init(
        onEncodedFrame: @escaping (
            _ codec: UInt8,
            _ keyframe: Bool,
            _ rtpTs90k: UInt32,
            _ capDelta10us: UInt16,
            _ encDelta10us: UInt16,
            _ annexB: Data
        ) -> Void,
        onAudioPcm: @escaping (_ samples: [Int16]) -> Void
    ) {
        self.encoder = MacVideoToolboxEncoder(onEncodedFrame: onEncodedFrame)
        self.onAudioPcm = onAudioPcm
        super.init()
    }

    private static func backingPixelSize(for display: SCDisplay) -> (width: Int, height: Int) {
        if let mode = CGDisplayCopyDisplayMode(display.displayID),
           mode.pixelWidth > 0,
           mode.pixelHeight > 0 {
            return (max(display.width, mode.pixelWidth), max(display.height, mode.pixelHeight))
        }
        return (display.width, display.height)
    }

    private func computeEffectiveCaptureSize() -> (Int, Int) {
        var targetW = max(2, customCaptureSize?.width ?? baseDisplayWidth)
        var targetH = max(2, customCaptureSize?.height ?? baseDisplayHeight)
        if customCaptureSize == nil && viewerMaxWidth >= 640 && viewerMaxHeight >= 480 {
            let capW = max(viewerMaxWidth, viewerMaxHeight)
            let capH = min(viewerMaxWidth, viewerMaxHeight)
            if targetW > capW || targetH > capH {
                let scale = min(Double(capW) / Double(targetW), Double(capH) / Double(targetH))
                targetW = Int((Double(targetW) * scale).rounded())
                targetH = Int((Double(targetH) * scale).rounded())
            }
        }
        // Cap proportionally to 4K encoder bounds before scalePct so 16:10 Retina / 5K / ultrawide
        // displays keep exact aspect ratio without letterboxing or cursor drift.
        if targetW > 3840 || targetH > 2160 {
            let scale = min(3840.0 / Double(targetW), 2160.0 / Double(targetH))
            targetW = Int((Double(targetW) * scale).rounded())
            targetH = Int((Double(targetH) * scale).rounded())
        }
        let currentScalePct = self.scalePct
        if currentScalePct < 100 {
            let factor = Double(max(25, min(100, currentScalePct))) / 100.0
            targetW = Int((Double(targetW) * factor).rounded())
            targetH = Int((Double(targetH) * factor).rounded())
        }
        if targetW < 640 || targetH < 480 {
            let upScale = max(640.0 / Double(max(1, targetW)), 480.0 / Double(max(1, targetH)))
            targetW = min(3840, Int((Double(targetW) * upScale).rounded()))
            targetH = min(2160, Int((Double(targetH) * upScale).rounded()))
        }
        let evenW = max(640, min(3840, (targetW / 2) * 2))
        let evenH = max(480, min(2160, (targetH / 2) * 2))
        return (evenW, evenH)
    }

    func configureEncoder(useHevc: Bool, bitrateKbps: UInt32, fps: UInt32, preferSoftware: Bool = false) {
        let clampedFps = max(15, min(144, fps))
        stateLock.lock()
        _targetFps = clampedFps
        lastUseHevc = useHevc
        lastBitrateKbps = bitrateKbps
        lastPreferSoftware = preferSoftware
        stateLock.unlock()
        encoder.configure(useHevc: useHevc, bitrateKbps: bitrateKbps, fps: clampedFps, preferSoftware: preferSoftware)
    }

    func requestKeyframe(retriggerIfPending: Bool = false) {
        guard encoder.requestKeyframe(retriggerIfPending: retriggerIfPending) else { return }
        videoQueue.async { [weak self] in
            guard let self, let pb = self.lastPixelBuffer else { return }
            guard self.encoder.isKeyframePending else { return }
            self.stateLock.lock()
            let expectedW = Int(self.currentWidth)
            let expectedH = Int(self.currentHeight)
            self.stateLock.unlock()
            guard CVPixelBufferGetWidth(pb) == expectedW,
                  CVPixelBufferGetHeight(pb) == expectedH else {
                // SCStream has not yet delivered a buffer at the resized dimensions;
                // keep `forceNextKeyframe` armed for the upcoming resized frame.
                return
            }
            let now = CMTime(seconds: CFAbsoluteTimeGetCurrent(), preferredTimescale: 90_000)
            self.encoder.encode(pixelBuffer: pb, pts: now, capDelta10us: 0)
        }
    }

    func setExcludedWindowIDs(_ ids: Set<CGWindowID>) {
        excludedWindowIDs = ids
    }

    func resetAutoRestartBudget() {
        stateLock.lock()
        autoRestartCount = 0
        lastAutoRestartAt = 0
        stateLock.unlock()
    }

    func start(
        displayIndex: Int = 0,
        fps: UInt32 = 60,
        bitrateKbps: UInt32 = 12_000,
        useHevc: Bool = false,
        preferSoftware: Bool = false,
        captureAudio: Bool = true,
        excludedWindowIDs: Set<CGWindowID>? = nil,
        showsCursor: Bool = true,
        viewerMaxWidth: Int = 0,
        viewerMaxHeight: Int = 0,
        scalePct: UInt32 = 100,
        cancelRecovery: Bool = true
    ) async throws -> [MacDisplayDescriptor] {
        if cancelRecovery {
            stateLock.lock()
            let prevTask = autoRestartTask
            autoRestartTask = nil
            stateLock.unlock()
            prevTask?.cancel()
        }
        await stopActiveStreamOnly()
        let clampedFps = max(15, min(144, fps))
        stateLock.lock()
        isCaptureDesired = true
        lastUseHevc = useHevc
        lastBitrateKbps = bitrateKbps
        lastPreferSoftware = preferSoftware
        lastCaptureAudio = captureAudio
        stateLock.unlock()
        self.activeDisplayIndex = max(0, displayIndex)
        self.targetFps = clampedFps
        self.captureAudio = captureAudio
        self.showsCursor = showsCursor
        self.viewerMaxWidth = viewerMaxWidth
        self.viewerMaxHeight = viewerMaxHeight
        self.scalePct = max(25, min(100, scalePct))
        if let excludedWindowIDs {
            self.excludedWindowIDs = excludedWindowIDs
        }

        let content = try await SCShareableContent.excludingDesktopWindows(false, onScreenWindowsOnly: true)
        guard !content.displays.isEmpty else {
            throw NSError(domain: "QlinkMacHost", code: -1, userInfo: [NSLocalizedDescriptionKey: "未检测到可捕获的显示器，请检查屏幕录制权限"])
        }

        let descriptors = Self.buildDisplayDescriptors(from: content.displays)
        let chosenIdx = min(self.activeDisplayIndex, content.displays.count - 1)
        let targetDisplay = content.displays[chosenIdx]
        self.currentDisplayID = targetDisplay.displayID
        let (pixelW, pixelH) = Self.backingPixelSize(for: targetDisplay)
        self.baseDisplayWidth = pixelW
        self.baseDisplayHeight = pixelH

        let (evenW, evenH) = computeEffectiveCaptureSize()
        self.currentWidth = UInt32(evenW)
        self.currentHeight = UInt32(evenH)

        encoder.configure(useHevc: useHevc, bitrateKbps: bitrateKbps, fps: clampedFps, preferSoftware: preferSoftware)
        encoder.prepare(width: Int32(evenW), height: Int32(evenH))
        onCaptureDimensionsChanged?(currentWidth, currentHeight, targetDisplay.displayID)

        let excludedSCWindows = content.windows.filter { self.excludedWindowIDs.contains($0.windowID) }
        let filter = SCContentFilter(display: targetDisplay, excludingWindows: excludedSCWindows)
        // Re-read latest showsCursor & targetFps in case commands arrived while awaiting SCShareableContent!
        let cursorSnapshot = self.showsCursor
        let fpsSnapshot = self.targetFps
        let cfg = makeStreamConfiguration(width: evenW, height: evenH)

        let newStream = SCStream(filter: filter, configuration: cfg, delegate: self)
        try newStream.addStreamOutput(self, type: .screen, sampleHandlerQueue: videoQueue)
        if captureAudio {
            do {
                try newStream.addStreamOutput(self, type: .audio, sampleHandlerQueue: audioQueue)
                try await newStream.startCapture()
                stateLock.lock()
                self.stream = newStream
                self.appliedStreamFps = fpsSnapshot
                self.appliedStreamWidth = UInt32(evenW)
                self.appliedStreamHeight = UInt32(evenH)
                self.appliedStreamCursor = cursorSnapshot
                stateLock.unlock()
                self.startIdleKeepaliveTimer()
                let latestCursor = self.showsCursor
                let latestFps = self.targetFps
                let latestScale = self.scalePct
                if latestCursor != cursorSnapshot || latestFps != fpsSnapshot {
                    await updateLiveStreamConfig(fps: latestFps, scalePct: latestScale, showsCursor: latestCursor)
                }
                MacHostDiagLog.write("SCStream started (video+audio) \(evenW)x\(evenH) fps=\(latestFps) cursor=\(latestCursor) sw=\(preferSoftware)")
                return descriptors
            } catch {
                MacHostDiagLog.write("SCStream audio start failed (\(error.localizedDescription)), falling back to video-only")
                // Fallback gracefully to video-only if macOS audio capture fails
                self.captureAudio = false
                let videoOnlyCfg = makeStreamConfiguration(width: evenW, height: evenH)
                let fallbackStream = SCStream(filter: filter, configuration: videoOnlyCfg, delegate: self)
                try fallbackStream.addStreamOutput(self, type: .screen, sampleHandlerQueue: videoQueue)
                try await fallbackStream.startCapture()
                stateLock.lock()
                self.stream = fallbackStream
                self.appliedStreamFps = fpsSnapshot
                self.appliedStreamWidth = UInt32(evenW)
                self.appliedStreamHeight = UInt32(evenH)
                self.appliedStreamCursor = cursorSnapshot
                stateLock.unlock()
                self.startIdleKeepaliveTimer()
                let latestCursor = self.showsCursor
                let latestFps = self.targetFps
                let latestScale = self.scalePct
                if latestCursor != cursorSnapshot || latestFps != fpsSnapshot {
                    await updateLiveStreamConfig(fps: latestFps, scalePct: latestScale, showsCursor: latestCursor)
                }
                MacHostDiagLog.write("SCStream started (video-only fallback) \(evenW)x\(evenH) cursor=\(latestCursor)")
                return descriptors
            }
        }
        try await newStream.startCapture()
        stateLock.lock()
        self.stream = newStream
        self.appliedStreamFps = fpsSnapshot
        self.appliedStreamWidth = UInt32(evenW)
        self.appliedStreamHeight = UInt32(evenH)
        self.appliedStreamCursor = cursorSnapshot
        stateLock.unlock()
        self.startIdleKeepaliveTimer()
        let latestCursor = self.showsCursor
        let latestFps = self.targetFps
        let latestScale = self.scalePct
        if latestCursor != cursorSnapshot || latestFps != fpsSnapshot {
            await updateLiveStreamConfig(fps: latestFps, scalePct: latestScale, showsCursor: latestCursor)
        }
        MacHostDiagLog.write("SCStream started (video-only) \(evenW)x\(evenH) cursor=\(latestCursor)")
        return descriptors
    }

    func updateExcludedWindows(_ windowIDs: Set<CGWindowID>) async {
        excludedWindowIDs = windowIDs
        guard let activeStream = stream else { return }
        guard let content = try? await SCShareableContent.excludingDesktopWindows(false, onScreenWindowsOnly: true),
              let disp = content.displays.first(where: { $0.displayID == currentDisplayID }) ?? content.displays.first else {
            return
        }
        let excludedSCWindows = content.windows.filter { windowIDs.contains($0.windowID) }
        let filter = SCContentFilter(display: disp, excludingWindows: excludedSCWindows)
        try? await activeStream.updateContentFilter(filter)
        encoder.requestKeyframe()
    }

    func updateCursorVisibility(_ visible: Bool) async {
        await updateLiveStreamConfig(fps: nil, scalePct: nil, showsCursor: visible)
    }

    /// Reconfigures active `SCStream` FPS (`minimumFrameInterval`), GPU resolution scaling (`scalePct`),
    /// and/or cursor visibility IN PLACE without tearing down the capture session.
    func updateLiveStreamConfig(fps: UInt32?, scalePct: UInt32?, showsCursor: Bool?) async {
        // 在同一把 stateLock 下原子更新并读取快照，避免竞态，且不持锁调用 computeEffectiveCaptureSize 防止重入死锁
        stateLock.lock()
        if let showsCursor {
            _showsCursor = showsCursor
        }
        if let fps {
            _targetFps = max(15, min(144, fps))
        }
        if let scalePct {
            _scalePct = max(25, min(100, scalePct))
        }
        let nextFps = _targetFps
        let nextScale = _scalePct
        let nextCursor = _showsCursor
        stateLock.unlock()

        let (evenW, evenH) = computeEffectiveCaptureSize()
        let nextW = UInt32(evenW)
        let nextH = UInt32(evenH)

        stateLock.lock()
        let activeStream = self.stream
        let sizeChanged = (nextW != appliedStreamWidth || nextH != appliedStreamHeight)
        let needsConfigUpdate = sizeChanged
            || (nextFps != appliedStreamFps)
            || (nextCursor != appliedStreamCursor)
        currentWidth = nextW
        currentHeight = nextH
        stateLock.unlock()

        guard needsConfigUpdate, let activeStream else { return }
        let cfg = makeStreamConfiguration(width: Int(nextW), height: Int(nextH))
        do {
            try await activeStream.updateConfiguration(cfg)
            stateLock.lock()
            appliedStreamFps = nextFps
            appliedStreamWidth = nextW
            appliedStreamHeight = nextH
            appliedStreamCursor = nextCursor
            stateLock.unlock()
            MacHostDiagLog.write("SCStream live config updated \(nextW)x\(nextH) fps=\(nextFps) scale=\(nextScale)% cursor=\(nextCursor)")
        } catch {
            MacHostDiagLog.write("SCStream updateConfiguration err=\(error.localizedDescription)")
        }
        if sizeChanged {
            onCaptureDimensionsChanged?(nextW, nextH, currentDisplayID)
            encoder.requestKeyframe()
        }
    }

    func updateCaptureResolution(width: Int?, height: Int?, fps: UInt32? = nil) async {
        if let fps {
            targetFps = max(15, min(144, fps))
        }
        if let width, let height, width >= 640, height >= 480 {
            customCaptureSize = (width, height)
        } else {
            customCaptureSize = nil
        }
        guard let activeStream = stream else { return }
        guard let content = try? await SCShareableContent.excludingDesktopWindows(false, onScreenWindowsOnly: true),
              let disp = content.displays.first(where: { $0.displayID == currentDisplayID }) ?? content.displays.first else {
            return
        }
        let (pixelW, pixelH) = Self.backingPixelSize(for: disp)
        baseDisplayWidth = pixelW
        baseDisplayHeight = pixelH
        let (evenW, evenH) = computeEffectiveCaptureSize()
        stateLock.lock()
        currentWidth = UInt32(evenW)
        currentHeight = UInt32(evenH)
        stateLock.unlock()
        let cfg = makeStreamConfiguration(width: evenW, height: evenH)
        try? await activeStream.updateConfiguration(cfg)
        stateLock.lock()
        appliedStreamFps = _targetFps
        appliedStreamWidth = UInt32(evenW)
        appliedStreamHeight = UInt32(evenH)
        stateLock.unlock()
        onCaptureDimensionsChanged?(UInt32(evenW), UInt32(evenH), disp.displayID)
        requestKeyframe(retriggerIfPending: true)
    }

    func stop() async {
        stateLock.lock()
        isCaptureDesired = false
        autoRestartCount = 0
        let pendingTask = autoRestartTask
        autoRestartTask = nil
        stateLock.unlock()
        pendingTask?.cancel()
        await stopActiveStreamOnly()
    }

    private func stopActiveStreamOnly() async {
        stopIdleKeepaliveTimer()
        videoQueue.sync {
            self.lastPixelBuffer = nil
            self.receivedScreenFrames = 0
        }
        stateLock.lock()
        let active = stream
        stream = nil
        appliedStreamFps = 0
        appliedStreamWidth = 0
        appliedStreamHeight = 0
        stateLock.unlock()
        if let s = active {
            try? await s.stopCapture()
        }
        encoder.invalidate()
    }

    private func startIdleKeepaliveTimer() {
        stopIdleKeepaliveTimer()
        let timer = DispatchSource.makeTimerSource(queue: videoQueue)
        timer.schedule(deadline: .now() + 0.5, repeating: 0.75)
        timer.setEventHandler { [weak self] in
            guard let self, let pb = self.lastPixelBuffer else { return }
            self.stateLock.lock()
            let expectedW = Int(self.currentWidth)
            let expectedH = Int(self.currentHeight)
            self.stateLock.unlock()
            guard CVPixelBufferGetWidth(pb) == expectedW,
                  CVPixelBufferGetHeight(pb) == expectedH else { return }
            let now = CFAbsoluteTimeGetCurrent()
            if now - self.lastFrameAt >= 0.7 {
                self.lastFrameAt = now
                let pts = CMTime(seconds: now, preferredTimescale: 90_000)
                self.encoder.encode(pixelBuffer: pb, pts: pts)
            }
        }
        stateLock.lock()
        let prev = idleRefreshTimer
        idleRefreshTimer = timer
        stateLock.unlock()
        prev?.cancel()
        timer.resume()
    }

    private func stopIdleKeepaliveTimer() {
        stateLock.lock()
        let prev = idleRefreshTimer
        idleRefreshTimer = nil
        stateLock.unlock()
        prev?.cancel()
    }

    func stream(_ stream: SCStream, didStopWithError error: Error) {
        stateLock.lock()
        let isCurrent = (self.stream === stream)
        if isCurrent {
            self.stream = nil
        }
        let shouldRecover = isCurrent && isCaptureDesired
        stateLock.unlock()
        guard isCurrent else { return }

        stopIdleKeepaliveTimer()
        MacHostDiagLog.write("SCStream didStopWithError: \(error.localizedDescription)")
        onStreamError?(error.localizedDescription)
        if shouldRecover {
            scheduleAutoRestart(reason: error.localizedDescription)
        }
    }

    private func scheduleAutoRestart(reason: String) {
        stateLock.lock()
        guard isCaptureDesired else {
            stateLock.unlock()
            return
        }
        let now = CFAbsoluteTimeGetCurrent()
        if now - lastAutoRestartAt > 30.0 {
            autoRestartCount = 0
        }
        if autoRestartCount >= 5 {
            stateLock.unlock()
            MacHostDiagLog.write("SCStream auto-restart rate-limited (5/30s), waiting for wake or session event")
            return
        }
        autoRestartCount += 1
        let attempt = autoRestartCount
        let delaySec = min(5.0, max(1.0, Double(attempt)))
        lastAutoRestartAt = now
        let prevTask = autoRestartTask
        let task = Task { [weak self] in
            try? await Task.sleep(nanoseconds: UInt64(delaySec * 1_000_000_000))
            guard !Task.isCancelled, let self else { return }
            self.stateLock.lock()
            let stillDesired = self.isCaptureDesired
            let alreadyRunning = (self.stream != nil)
            let fps = self._targetFps
            let bitrate = self.lastBitrateKbps
            let useHevc = self.lastUseHevc
            let preferSw = self.lastPreferSoftware
            let audio = self.lastCaptureAudio
            let cursor = self._showsCursor
            let scale = self._scalePct
            self.stateLock.unlock()
            guard stillDesired && !alreadyRunning else { return }

            let dispIdx = self.activeDisplayIndex
            let excluded = self.excludedWindowIDs
            let vMaxW = self.viewerMaxWidth
            let vMaxH = self.viewerMaxHeight
            MacHostDiagLog.write("SCStream auto-restart attempt #\(attempt) after \(String(format: "%.1f", delaySec))s (reason=\(reason))")
            do {
                let descs = try await self.start(
                    displayIndex: dispIdx,
                    fps: fps,
                    bitrateKbps: bitrate,
                    useHevc: useHevc,
                    preferSoftware: preferSw,
                    captureAudio: audio,
                    excludedWindowIDs: excluded,
                    showsCursor: cursor,
                    viewerMaxWidth: vMaxW,
                    viewerMaxHeight: vMaxH,
                    scalePct: scale,
                    cancelRecovery: false
                )
                MacHostDiagLog.write("SCStream auto-restart succeeded on attempt #\(attempt)")
                self.onStreamRecovered?(descs)
                self.requestKeyframe(retriggerIfPending: true)
            } catch {
                MacHostDiagLog.write("SCStream auto-restart attempt #\(attempt) failed: \(error.localizedDescription)")
                if !Task.isCancelled {
                    self.scheduleAutoRestart(reason: error.localizedDescription)
                }
            }
        }
        autoRestartTask = task
        stateLock.unlock()
        prevTask?.cancel()
    }

    private func makeStreamConfiguration(width: Int, height: Int) -> SCStreamConfiguration {
        let cfg = SCStreamConfiguration()
        cfg.width = width
        cfg.height = height
        cfg.scalesToFit = true
        cfg.minimumFrameInterval = CMTime(value: 1, timescale: CMTimeScale(max(15, targetFps)))
        cfg.pixelFormat = kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange
        cfg.queueDepth = 4
        cfg.showsCursor = showsCursor
        if captureAudio {
            cfg.capturesAudio = true
            cfg.sampleRate = 48_000
            cfg.channelCount = 2
            cfg.excludesCurrentProcessAudio = true
        }
        return cfg
    }

    static func buildDisplayDescriptors(from scDisplays: [SCDisplay]) -> [MacDisplayDescriptor] {
        let mainId = CGMainDisplayID()
        return scDisplays.enumerated().map { idx, disp in
            let mode = CGDisplayCopyDisplayMode(disp.displayID)
            let refresh = UInt32(max(60, Int((mode?.refreshRate ?? 60).rounded())))
            let pixelW = UInt32(mode?.pixelWidth ?? disp.width)
            let pixelH = UInt32(mode?.pixelHeight ?? disp.height)
            let scalePct = disp.width > 0 ? UInt32((Double(pixelW) / Double(disp.width) * 100.0).rounded()) : 100

            var modesSet: [(Int, Int)] = []
            if let allModes = CGDisplayCopyAllDisplayModes(disp.displayID, nil) as? [CGDisplayMode] {
                for m in allModes {
                    let mw = m.width
                    let mh = m.height
                    guard mw >= 800, mh >= 600 else { continue }
                    if !modesSet.contains(where: { $0.0 == mw && $0.1 == mh }) {
                        modesSet.append((mw, mh))
                    }
                }
            }
            for fallback in [(3840, 2160), (2560, 1440), (1920, 1080), (1600, 900), (1280, 720)] {
                if fallback.0 <= max(disp.width, Int(pixelW))
                    && !modesSet.contains(where: { $0.0 == fallback.0 && $0.1 == fallback.1 }) {
                    modesSet.append(fallback)
                }
            }
            modesSet.sort { lhs, rhs in
                if lhs.0 != rhs.0 { return lhs.0 > rhs.0 }
                return lhs.1 > rhs.1
            }
            let modeStrings = modesSet.prefix(10).map { "\($0.0)x\($0.1)" }

            return MacDisplayDescriptor(
                index: UInt32(idx),
                device_name: "display\(idx)",
                friendly_name: disp.displayID == mainId
                    ? "主显示器 (\(disp.width)×\(disp.height))"
                    : "显示器 \(idx + 1) (\(disp.width)×\(disp.height))",
                width: UInt32(disp.width),
                height: UInt32(disp.height),
                refresh_hz: refresh,
                scale_pct: max(100, scalePct),
                is_primary: disp.displayID == mainId,
                is_virtual: false,
                native_width: pixelW,
                native_height: pixelH,
                supported_modes: modeStrings
            )
        }
    }

    func stream(_ stream: SCStream, didOutputSampleBuffer sampleBuffer: CMSampleBuffer, of type: SCStreamOutputType) {
        guard CMSampleBufferIsValid(sampleBuffer) else { return }
        switch type {
        case .screen:
            guard let pixelBuffer = CMSampleBufferGetImageBuffer(sampleBuffer) else { return }
            lastPixelBuffer = pixelBuffer
            lastFrameAt = CFAbsoluteTimeGetCurrent()
            receivedScreenFrames &+= 1
            if receivedScreenFrames <= 3 {
                MacHostDiagLog.write("SCStream video frame #\(receivedScreenFrames) \(CVPixelBufferGetWidth(pixelBuffer))x\(CVPixelBufferGetHeight(pixelBuffer))")
            }
            let pts = CMSampleBufferGetPresentationTimeStamp(sampleBuffer)
            var cap10us: UInt16 = 0
            if pts.isNumeric {
                let hostNow = CMClockGetTime(CMClockGetHostTimeClock())
                let deltaSec = CMTimeGetSeconds(CMTimeSubtract(hostNow, pts))
                if deltaSec > 0 && deltaSec < 0.25 {
                    cap10us = UInt16(min(65_535, Int((deltaSec * 100_000.0).rounded())))
                }
            }
            encoder.encode(pixelBuffer: pixelBuffer, pts: pts, capDelta10us: cap10us)
        case .audio:
            processCapturedAudio(sampleBuffer)
        default:
            break
        }
    }

    private func processCapturedAudio(_ sampleBuffer: CMSampleBuffer) {
        guard let fmtDesc = CMSampleBufferGetFormatDescription(sampleBuffer),
              let asbdPtr = CMAudioFormatDescriptionGetStreamBasicDescription(fmtDesc) else { return }
        let asbd = asbdPtr.pointee
        let frames = CMSampleBufferGetNumSamples(sampleBuffer)
        guard frames > 0 else { return }

        var blockBuf: CMBlockBuffer?
        var ablSize: Int = 0
        CMSampleBufferGetAudioBufferListWithRetainedBlockBuffer(
            sampleBuffer,
            bufferListSizeNeededOut: &ablSize,
            bufferListOut: nil,
            bufferListSize: 0,
            blockBufferAllocator: nil,
            blockBufferMemoryAllocator: nil,
            flags: 0,
            blockBufferOut: nil
        )
        guard ablSize > 0 else { return }
        let rawAbl = UnsafeMutableRawPointer.allocate(byteCount: ablSize, alignment: MemoryLayout<AudioBufferList>.alignment)
        defer { rawAbl.deallocate() }
        let ablPtr = rawAbl.assumingMemoryBound(to: AudioBufferList.self)
        let st = CMSampleBufferGetAudioBufferListWithRetainedBlockBuffer(
            sampleBuffer,
            bufferListSizeNeededOut: nil,
            bufferListOut: ablPtr,
            bufferListSize: ablSize,
            blockBufferAllocator: kCFAllocatorDefault,
            blockBufferMemoryAllocator: kCFAllocatorDefault,
            flags: kCMSampleBufferFlag_AudioBufferList_Assure16ByteAlignment,
            blockBufferOut: &blockBuf
        )
        guard st == noErr else { return }

        let abl = UnsafeMutableAudioBufferListPointer(ablPtr)
        let isFloat = (asbd.mFormatFlags & kAudioFormatFlagIsFloat) != 0
        let isNonInterleaved = (asbd.mFormatFlags & kAudioFormatFlagIsNonInterleaved) != 0
        let channels = Int(max(1, asbd.mChannelsPerFrame))

        audioScratch.removeAll(keepingCapacity: true)
        audioScratch.reserveCapacity(frames * 2)

        if isFloat {
            if isNonInterleaved && abl.count >= 2,
               let lPtr = abl[0].mData?.assumingMemoryBound(to: Float.self),
               let rPtr = abl[1].mData?.assumingMemoryBound(to: Float.self) {
                for i in 0..<frames {
                    audioScratch.append(Int16(max(-1.0, min(1.0, lPtr[i])) * 32767.0))
                    audioScratch.append(Int16(max(-1.0, min(1.0, rPtr[i])) * 32767.0))
                }
            } else if let ptr = abl[0].mData?.assumingMemoryBound(to: Float.self) {
                for i in 0..<frames {
                    let l = ptr[i * channels]
                    let r = channels >= 2 ? ptr[i * channels + 1] : l
                    audioScratch.append(Int16(max(-1.0, min(1.0, l)) * 32767.0))
                    audioScratch.append(Int16(max(-1.0, min(1.0, r)) * 32767.0))
                }
            }
        }
        guard !audioScratch.isEmpty else { return }

        // Emit in 960-frame (20ms @ 48kHz) stereo chunks matching Qlink ADPCM packet cadence
        let chunkSamples = 960 * 2
        var offset = 0
        while offset < audioScratch.count {
            let end = min(offset + chunkSamples, audioScratch.count)
            onAudioPcm(Array(audioScratch[offset..<end]))
            offset = end
        }
    }
}

/// Manages the native macOS Host lifecycle (`QlinkHost` C-ABI + ScreenCaptureKit + VideoToolbox + CGEvent + System Services).
@MainActor
final class MacHostManager: ObservableObject {
    @Published var isHosting: Bool = false
    @Published var hostStateText: String = "未开启被控"
    @Published var activeViewerName: String? = nil
    @Published var activeViewerPlatform: String = "windows"
    @Published var activeViewerSameAccount: Bool = true
    @Published var sessionStartedAt: Date? = nil
    @Published var activeRoute: String = "-"
    @Published var localDeviceId: String = "初始化中..."
    @Published var assistCode: String = ""
    @Published var sameAccountAutoApprove: Bool = true
    @Published var useHevcEncoder: Bool = false
    @Published var useSoftwareEncoder: Bool = false
    @Published var blockSensitiveClipboard: Bool = true
    @Published var captureSystemAudio: Bool = true
    @Published var targetFps: UInt32 = 60
    @Published var targetBitrateKbps: UInt32 = 8000
    @Published var mapViewerCtrlToCommand: Bool = false {
        didSet { injector.mapCtrlToCommand = mapViewerCtrlToCommand }
    }

    // TCC & System Services state
    @Published var screenRecordingGranted: Bool = false
    @Published var accessibilityGranted: Bool = false
    @Published var inputMonitoringGranted: Bool = false
    @Published var microphoneStatus: AVAuthorizationStatus = .notDetermined
    @Published var automationStatus: MacAutomationStatus = .notDetermined
    @Published var isAdHocSigned: Bool = false
    @Published var runningBundlePath: String = Bundle.main.bundlePath
    @Published var autostartStatus: MacAutostartStatus = .notRegistered
    @Published var preventSleepEnabled: Bool = false
    @Published var fileRootPath: String = FileManager.default.homeDirectoryForCurrentUser.path
    @Published var fileAccessWarning: String? = nil

    // Host security policies & live session controls
    @Published var allowRemoteAssist: Bool = true
    @Published var allowFileTransfer: Bool = true
    @Published var clipboardMode: UInt32 = QlinkHostClipboardMode.bidirectional
    @Published var privacyCurtainActive: Bool = false
    @Published var privacyWallpaperId: String = "tech_grid"
    @Published var hostMuted: Bool = false
    @Published var restoreMuteOnExit: Bool = false
    @Published var lockOnExit: Bool = false
    @Published var lastHostActionFeedback: String? = nil

    // Session & display telemetry
    @Published var pendingRequest: PendingIncomingRequest? = nil
    @Published var displays: [MacDisplayDescriptor] = []
    @Published var activeDisplayIndex: Int = 0
    @Published var activeWidth: UInt32 = 0
    @Published var activeHeight: UInt32 = 0
    @Published var lastError: String? = nil
    @Published var pushedVideoFrames: UInt64 = 0
    @Published var slidingRlncEnabled: Bool = false

    let privacyCurtain = MacPrivacyCurtainController()
    private let sys = MacSystemServices.shared

    private var hostHandle: OpaquePointer?
    private let injector = MacInputInjector()
    private var capturePipeline: MacScreenCapturePipeline?
    private var captureStartTask: Task<Void, Never>? = nil
    private var activeSessionId: String? = nil
    private let viewerAudioEngine = LowLatencyAudioEngine()
    private var clipboardTimer: Timer?
    private var lastClipboardChangeCount: Int = NSPasteboard.general.changeCount
    private var lastRemoteClipboard: String = ""
    private var preSessionMuteState: Bool? = nil
    private var captureShowsCursor: Bool = true
    private var explicitCursorVisibilityForSession: (sid: String, visible: Bool)? = nil
    private var negotiatedUseHevc: Bool = false
    private var sessionCodecLockedToH264: Bool = false
    private var activeScalePct: UInt32 = 100
    private var activeViewerMaxWidth: Int = 0
    private var activeViewerMaxHeight: Int = 0
    private var originalDisplayModes: [CGDirectDisplayID: CGDisplayMode] = [:]
    private var selfPtr: UnsafeMutableRawPointer?
    private let frameCounterLock = NSLock()
    private var internalPushedFrames: UInt64 = 0
    private var lastPublishedFramesAt: CFAbsoluteTime = 0
    nonisolated(unsafe) private var wakeObservers: [NSObjectProtocol] = []
    nonisolated(unsafe) private var appActiveObserver: NSObjectProtocol? = nil
    nonisolated(unsafe) private var wakeRecoveryTask: Task<Void, Never>? = nil
    private var lastHostingHubHttp: String? = nil
    private var lastHostingDeviceName: String? = nil
    private var lastHostStateCode: Int32 = QLINK_HOST_STATE_STOPPED

    private var effectiveUseHevc: Bool {
        !useSoftwareEncoder && !sessionCodecLockedToH264 && (useHevcEncoder || negotiatedUseHevc)
    }

    init() {
        let dir = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask).first
        let idPath: String?
        if let dir {
            let appDir = dir.appendingPathComponent("Qlink", isDirectory: true)
            try? FileManager.default.createDirectory(at: appDir, withIntermediateDirectories: true)
            idPath = appDir.appendingPathComponent("qlink-macos-identity.json").path
        } else {
            idPath = nil
        }

        if let idPath {
            hostHandle = idPath.withCString { cPath in
                "macos".withCString { cPlat in
                    qlink_host_create(cPath, cPlat)
                }
            }
        } else {
            hostHandle = "macos".withCString { qlink_host_create(nil, $0) }
        }

        if let h = hostHandle {
            var buf = [CChar](repeating: 0, count: 64)
            if qlink_host_device_id(h, &buf, buf.count) > 0 {
                localDeviceId = String(cString: buf)
            }
        }

        wirePrivacyCurtainCallbacks()
        installWorkspaceWakeObservers()
        installAppActiveObserver()
        applyPolicyFlags()
        refreshAssistCode()
        refreshPermissions()
    }

    deinit {
        clipboardTimer?.invalidate()
        wakeRecoveryTask?.cancel()
        for obs in wakeObservers {
            NSWorkspace.shared.notificationCenter.removeObserver(obs)
        }
        if let obs = appActiveObserver {
            NotificationCenter.default.removeObserver(obs)
        }
        if let h = hostHandle {
            qlink_host_set_desktop_input_callback(h, nil, nil)
            qlink_host_destroy(h)
        }
    }

    private func installAppActiveObserver() {
        appActiveObserver = NotificationCenter.default.addObserver(
            forName: NSApplication.didBecomeActiveNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            Task { @MainActor [weak self] in
                self?.refreshPermissions()
            }
        }
    }

    private func installWorkspaceWakeObservers() {
        let nc = NSWorkspace.shared.notificationCenter
        let screensObs = nc.addObserver(
            forName: NSWorkspace.screensDidWakeNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            Task { @MainActor [weak self] in
                self?.handleWorkspaceWake(systemWake: false, reason: "screensDidWake")
            }
        }
        let sysObs = nc.addObserver(
            forName: NSWorkspace.didWakeNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            Task { @MainActor [weak self] in
                self?.handleWorkspaceWake(systemWake: true, reason: "didWake")
            }
        }
        wakeObservers = [screensObs, sysObs]
    }

    private func handleWorkspaceWake(systemWake: Bool, reason: String) {
        MacHostDiagLog.write("Workspace wake (\(reason)) isHosting=\(isHosting) activeSession=\(activeSessionId ?? "-")")
        if preventSleepEnabled {
            _ = sys.setPreventSleep(true)
        }
        wakeRecoveryTask?.cancel()
        wakeRecoveryTask = Task { @MainActor [weak self] in
            // Allow display server & Wi-Fi/NIC a short moment to settle after wake.
            try? await Task.sleep(nanoseconds: 500_000_000)
            guard !Task.isCancelled, let self else { return }

            if self.activeSessionId != nil || self.activeViewerName != nil {
                self.capturePipeline?.resetAutoRestartBudget()
                self.startScreenCaptureIfNeeded()
            }

            guard self.isHosting, let hubHttp = self.lastHostingHubHttp else { return }
            let needsSignalingProbe = systemWake
                || self.lastHostStateCode == QLINK_HOST_STATE_ERROR
                || self.lastHostStateCode == QLINK_HOST_STATE_STOPPED
            guard needsSignalingProbe else { return }

            let probeDelaysNs: [UInt64] = [0, 1_500_000_000, 3_000_000_000, 5_000_000_000]
            var reachable = false
            for delayNs in probeDelaysNs {
                if delayNs > 0 {
                    try? await Task.sleep(nanoseconds: delayNs)
                }
                guard !Task.isCancelled, self.isHosting else { return }
                if await self.probeHubReachability(hubHttp: hubHttp) {
                    reachable = true
                    break
                }
            }
            guard !Task.isCancelled, self.isHosting else { return }
            MacHostDiagLog.write("Wake network probe finished reachable=\(reachable) state=\(self.lastHostStateCode) activeSession=\(self.activeSessionId ?? "-")")
            if reachable && self.activeSessionId == nil {
                self.startHosting(hubHttp: hubHttp, deviceName: self.lastHostingDeviceName)
            }
        }
    }

    private func probeHubReachability(hubHttp: String) async -> Bool {
        let base = hubHttp.trimmingCharacters(in: .whitespacesAndNewlines).trimmingCharacters(in: CharacterSet(charactersIn: "/"))
        guard let url = URL(string: "\(base)/api/health") else { return false }
        var req = URLRequest(url: url)
        req.httpMethod = "GET"
        req.timeoutInterval = 4.0
        req.cachePolicy = .reloadIgnoringLocalAndRemoteCacheData
        do {
            let (_, resp) = try await URLSession.shared.data(for: req)
            if let http = resp as? HTTPURLResponse {
                return (200..<500).contains(http.statusCode)
            }
            return true
        } catch {
            return false
        }
    }

    private func wirePrivacyCurtainCallbacks() {
        privacyCurtain.onVisibilityChanged = { [weak self] active, windowIDs in
            guard let self else { return }
            self.privacyCurtainActive = active
            let idSet = Set(windowIDs)
            self.capturePipeline?.setExcludedWindowIDs(idSet)
            Task {
                await self.capturePipeline?.updateExcludedWindows(idSet)
            }
            self.pushHostStatusSnapshot(
                width: self.activeWidth,
                height: self.activeHeight,
                privacyPaused: false
            )
        }
        privacyCurtain.onLocalExitRequested = { [weak self] in
            guard let self else { return }
            self.privacyCurtainActive = false
            self.lastHostActionFeedback = "本机已按 ⌘⌥P 退出防窥屏保护"
            DevTelemetry.log(
                level: "INFO",
                domain: "host.privacy",
                action: "local_hotkey_exit",
                outcome: "ok",
                phase: self.activeViewerName != nil ? "CONNECTED" : "IDLE"
            )
        }
    }

    // MARK: - Permissions & System Service Controls

    /// Silent read-only permission status refresh. Never calls ScreenCaptureKit enumeration
    /// or scans Desktop/Documents/Downloads so app launch & focus changes never trigger TCC popups.
    func refreshPermissions() {
        screenRecordingGranted = sys.isScreenRecordingGranted()
        accessibilityGranted = sys.isAccessibilityGranted()
        inputMonitoringGranted = sys.isInputMonitoringGranted()
        microphoneStatus = sys.microphoneAuthorizationStatus()
        automationStatus = sys.automationStatusForSystemEvents()
        let sigDiag = sys.codeSignatureDiagnostics()
        isAdHocSigned = sigDiag.isAdHoc
        runningBundlePath = sigDiag.bundlePath
        autostartStatus = sys.autostartStatus()
        preventSleepEnabled = sys.isPreventSleepEnabled()
        hostMuted = sys.isSystemMuted()
    }

    func reportFileAccessError(_ error: Error, path: String) {
        if let warning = MacSystemServices.filePermissionWarning(for: error, path: path) {
            fileAccessWarning = warning
        }
    }

    func clearFileAccessWarning() {
        fileAccessWarning = nil
    }

    func requestAutomationPermission(completion: ((MacAutomationStatus) -> Void)? = nil) {
        sys.requestAutomationPermissionForSystemEvents(openSettingsIfDenied: true) { [weak self] status in
            self?.automationStatus = status
            if status == .granted {
                self?.lastHostActionFeedback = "已授权自动化控制（System Events）"
            } else if status == .denied {
                self?.lastHostActionFeedback = "自动化控制权限已被拒绝，请在刚打开的「系统设置 → 自动化」中勾选 Qlink"
            }
            completion?(status)
        }
    }

    func relaunchApplication() {
        sys.relaunchApp()
    }

    func requestScreenRecordingPermission() {
        _ = sys.requestScreenRecordingPermission(openSettings: true)
        lastHostActionFeedback = MacSystemServices.screenRecordingRestartHint
        DispatchQueue.main.asyncAfter(deadline: .now() + 1.0) { [weak self] in
            self?.refreshPermissions()
        }
    }

    func requestAccessibilityPermission() {
        _ = sys.requestAccessibilityPermission(prompt: true, openSettings: true)
        DispatchQueue.main.asyncAfter(deadline: .now() + 1.0) { [weak self] in
            self?.refreshPermissions()
        }
    }

    func requestInputMonitoringPermission() {
        _ = sys.requestInputMonitoringPermission(openSettings: true)
        DispatchQueue.main.asyncAfter(deadline: .now() + 1.0) { [weak self] in
            self?.refreshPermissions()
        }
    }

    func requestMicrophonePermission(completion: ((Bool) -> Void)? = nil) {
        sys.requestMicrophonePermission(openSettingsIfDenied: true) { [weak self] granted in
            self?.microphoneStatus = self?.sys.microphoneAuthorizationStatus() ?? .notDetermined
            completion?(granted)
        }
    }

    func openSystemPrivacyPane(_ pane: MacPrivacyPane) {
        if pane == .localNetwork {
            sys.triggerLocalNetworkPrompt()
        }
        sys.openSystemPrivacyPane(pane)
    }

    func setPreventSleep(_ enabled: Bool) {
        UserDefaults.standard.set(enabled, forKey: "qlink.mac.preventSleep")
        let ok = sys.setPreventSleep(enabled)
        preventSleepEnabled = sys.isPreventSleepEnabled()
        if !ok && enabled {
            lastHostActionFeedback = "创建防休眠电源断言失败"
        }
    }

    @discardableResult
    func setAutostartEnabled(_ enabled: Bool) -> MacAutostartStatus {
        switch sys.setAutostartEnabled(enabled) {
        case .success(let st):
            autostartStatus = st
            if st == .requiresApproval {
                lastHostActionFeedback = st.displayLabel
            }
            return st
        case .failure(let err):
            autostartStatus = sys.autostartStatus()
            lastHostActionFeedback = err.message
            return autostartStatus
        }
    }

    func setHostMuted(_ muted: Bool) {
        if sys.setSystemMuted(muted) {
            hostMuted = muted
        } else {
            hostMuted = sys.isSystemMuted()
            lastHostActionFeedback = "当前音频输出设备不支持系统静音控制"
        }
    }

    func setPrivacyScreen(enabled: Bool, wallpaperId: String? = nil) {
        if let wallpaperId, !wallpaperId.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            let preset = MacPrivacyWallpaperPreset.resolve(wallpaperId)
            privacyWallpaperId = preset.id
        }
        if enabled {
            privacyCurtain.show(wallpaperId: privacyWallpaperId)
            lastHostActionFeedback = "防窥屏已开启（\(privacyCurtain.activePreset.label)），本机按 ⌘⌥P 可退出"
        } else {
            privacyCurtain.hide()
            lastHostActionFeedback = "防窥屏已关闭"
        }
    }

    func setFileRoot(_ path: String) {
        let trimmed = path.trimmingCharacters(in: .whitespacesAndNewlines)
        fileRootPath = trimmed.isEmpty ? FileManager.default.homeDirectoryForCurrentUser.path : trimmed
        applyPolicyFlags()
    }

    func applyPolicyFlags() {
        if let h = hostHandle {
            QlinkBridge.setHostPolicyFlags(
                host: h,
                allowRemoteAssist: allowRemoteAssist,
                allowFileTransfer: allowFileTransfer,
                clipboardMode: clipboardMode
            )
            fileRootPath.withCString { qlink_host_set_file_root(h, $0) }
        }
    }

    // MARK: - Assist Code & Hosting Lifecycle

    func refreshAssistCode() {
        let digits = (0..<6).map { _ in String(Int.random(in: 0...9)) }.joined()
        assistCode = digits
        if let h = hostHandle {
            digits.withCString { qlink_host_set_assist_code(h, $0) }
        }
    }

    func setCustomAssistCode(_ code: String) {
        let trimmed = code.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return }
        assistCode = trimmed
        if let h = hostHandle {
            trimmed.withCString { qlink_host_set_assist_code(h, $0) }
        }
    }

    func startHosting(hubHttp: String, deviceName: String? = nil) {
        guard let h = hostHandle else { return }
        lastHostingHubHttp = hubHttp
        lastHostingDeviceName = deviceName
        refreshPermissions()
        applyPolicyFlags()
        lastError = nil

        let wsUrl = HubAccountClient.httpToWs(hubHttp)
        let hostName = deviceName ?? (Host.current().localizedName ?? "Qlink Mac")
        qlink_host_set_same_account_auto_approve(h, sameAccountAutoApprove)
        assistCode.withCString { qlink_host_set_assist_code(h, $0) }
        (useHevcEncoder ? "hevc" : "h264").withCString { qlink_host_set_codec_name(h, $0) }

        let ud = Unmanaged.passUnretained(self).toOpaque()
        selfPtr = ud

        // Register zero-allocation desktop input callback (mouse/wheel/keyboard/host commands)
        qlink_host_set_desktop_input_callback(h, ud) { userData, kind, f0, f1, i0, i1, flag, textPtr in
            guard let userData else { return }
            let mgr = Unmanaged<MacHostManager>.fromOpaque(userData).takeUnretainedValue()
            let argStr = textPtr.map { String(cString: $0) } ?? ""
            mgr.handleDesktopInput(kind: kind, f0: f0, f1: f1, i0: i0, i1: i1, flag: flag, arg: argStr)
        }

        var cbs = QlinkHostCallbacks()
        cbs.user_data = ud
        cbs.on_host_state = { userData, code, detailPtr in
            guard let userData else { return }
            let mgr = Unmanaged<MacHostManager>.fromOpaque(userData).takeUnretainedValue()
            let detail = detailPtr.map { String(cString: $0) } ?? ""
            Task { @MainActor in
                mgr.onHostStateChanged(code: code, detail: detail)
            }
        }
        cbs.on_incoming_request = { userData, sidPtr, namePtr, platPtr, sameAcc in
            guard let userData else { return }
            let mgr = Unmanaged<MacHostManager>.fromOpaque(userData).takeUnretainedValue()
            let sid = sidPtr.map { String(cString: $0) } ?? ""
            let name = namePtr.map { String(cString: $0) } ?? "未知设备"
            let plat = platPtr.map { String(cString: $0) } ?? "unknown"
            Task { @MainActor in
                if !mgr.sys.isAccessibilityGranted() {
                    _ = mgr.sys.requestAccessibilityPermission(prompt: true, openSettings: false)
                }
                mgr.pendingRequest = PendingIncomingRequest(
                    sessionId: sid,
                    viewerName: name,
                    viewerPlatform: plat,
                    sameAccount: sameAcc
                )
                NSApp.requestUserAttention(.criticalRequest)
            }
        }
        cbs.on_session_event = { userData, jsonPtr in
            guard let userData, let jsonPtr else { return }
            let mgr = Unmanaged<MacHostManager>.fromOpaque(userData).takeUnretainedValue()
            let raw = String(cString: jsonPtr)
            Task { @MainActor in
                mgr.onSessionEventJson(raw)
            }
        }
        cbs.on_text_input = { userData, textPtr in
            guard let userData, let textPtr else { return }
            let mgr = Unmanaged<MacHostManager>.fromOpaque(userData).takeUnretainedValue()
            let txt = String(cString: textPtr)
            mgr.injector.injectText(txt)
        }
        cbs.on_clipboard = { userData, textPtr in
            guard let userData, let textPtr else { return }
            let mgr = Unmanaged<MacHostManager>.fromOpaque(userData).takeUnretainedValue()
            let txt = String(cString: textPtr)
            Task { @MainActor in
                mgr.applyRemoteClipboard(txt)
            }
        }
        cbs.on_viewer_audio_pcm = { userData, sr, ch, pcmPtr, count in
            guard let userData, let pcmPtr, count > 0 else { return }
            let mgr = Unmanaged<MacHostManager>.fromOpaque(userData).takeUnretainedValue()
            let samples = Array(UnsafeBufferPointer(start: pcmPtr, count: count))
            mgr.viewerAudioEngine.writePcm(sampleRate: sr, channels: ch, samples: samples)
        }
        cbs.on_encoder_config = { userData, bitrateKbps, fps, reqIdr in
            guard let userData else { return }
            let mgr = Unmanaged<MacHostManager>.fromOpaque(userData).takeUnretainedValue()
            Task { @MainActor in
                let fpsChanged = (mgr.targetFps != fps)
                mgr.targetBitrateKbps = bitrateKbps
                mgr.targetFps = fps
                mgr.capturePipeline?.configureEncoder(
                    useHevc: mgr.effectiveUseHevc,
                    bitrateKbps: bitrateKbps,
                    fps: fps,
                    preferSoftware: mgr.useSoftwareEncoder
                )
                if fpsChanged {
                    await mgr.capturePipeline?.updateLiveStreamConfig(fps: fps, scalePct: nil, showsCursor: nil)
                }
                if reqIdr {
                    mgr.capturePipeline?.requestKeyframe(retriggerIfPending: true)
                }
            }
        }

        let caps = UInt32(QLINK_MOBILE_CAP_TOUCH_INJECT) | UInt32(QLINK_MOBILE_CAP_AUDIO_CAPTURE)
        let rc = wsUrl.withCString { cHub in
            hostName.withCString { cName in
                qlink_host_start(h, cHub, cName, caps, cbs)
            }
        }
        if rc == 0 {
            isHosting = true
            hostStateText = "正在注册上线..."
            startClipboardPolling()
        } else {
            lastError = "启动被控端失败 (code=\(rc))"
        }
    }

    func stopHosting() {
        isHosting = false
        hostStateText = "未开启被控"
        activeViewerName = nil
        activeRoute = "-"
        pendingRequest = nil
        clipboardTimer?.invalidate()
        clipboardTimer = nil
        viewerAudioEngine.stop()
        performSessionCleanup(applyExitSecurityActions: false)

        if let h = hostHandle {
            qlink_host_stop(h)
        }
        Task {
            await capturePipeline?.stop()
            capturePipeline = nil
        }
    }

    func respondIncomingRequest(accept: Bool, allowControl: Bool) {
        guard let req = pendingRequest, let h = hostHandle else { return }
        let role = allowControl ? QLINK_ROLE_CONTROLLER : QLINK_ROLE_VIEWER
        req.sessionId.withCString { cSid in
            _ = qlink_host_respond_request(h, cSid, accept, role)
        }
        pendingRequest = nil
    }

    func kickCurrentSession() {
        if let h = hostHandle {
            qlink_host_kick_session(h, nil)
        }
    }

    func switchCaptureDisplay(to index: Int) {
        activeDisplayIndex = max(0, index)
        if activeViewerName != nil {
            startScreenCaptureIfNeeded()
        }
    }

    private func onHostStateChanged(code: Int32, detail: String) {
        lastHostStateCode = code
        switch code {
        case QLINK_HOST_STATE_STARTING:
            hostStateText = "连接信令中..."
        case QLINK_HOST_STATE_READY:
            hostStateText = "在线待机，等待连接"
            activeViewerName = nil
            activeRoute = "-"
            Task { await stopScreenCaptureOnly() }
        case QLINK_HOST_STATE_IN_SESSION:
            hostStateText = "远控会话中"
            activeViewerName = detail.isEmpty ? "远程设备" : detail
        case QLINK_HOST_STATE_ERROR:
            hostStateText = "被控端异常"
            lastError = detail
        default:
            hostStateText = "已停止"
            activeViewerName = nil
            Task { await stopScreenCaptureOnly() }
        }
    }

    private func onSessionEventJson(_ raw: String) {
        guard let data = raw.data(using: .utf8),
              let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
              let type = obj["type"] as? String else { return }
        let sid = obj["session_id"] as? String
        MacHostDiagLog.write("onSessionEvent type=\(type) sid=\(sid ?? "-") active=\(activeSessionId ?? "-")")
        if type == "session_started" {
            activeSessionId = sid
            activeViewerName = (obj["viewer_name"] as? String) ?? activeViewerName
            activeViewerPlatform = (obj["viewer_platform"] as? String) ?? "windows"
            activeViewerSameAccount = (obj["same_account"] as? Bool) ?? true
            sessionStartedAt = Date()
            activeRoute = (obj["route"] as? String) ?? "-"
            activeScalePct = 100
            sessionCodecLockedToH264 = false
            slidingRlncEnabled = (obj["sliding_rlnc_enabled"] as? Bool) ?? false
            let prefCodec = (obj["preferred_codec"] as? String)?.lowercased() ?? ""
            negotiatedUseHevc = (prefCodec == "hevc")
            if let h = hostHandle {
                (effectiveUseHevc ? "hevc" : "h264").withCString { qlink_host_set_codec_name(h, $0) }
            }
            if let initBr = obj["initial_bitrate_kbps"] as? UInt32, initBr >= 800 {
                targetBitrateKbps = initBr
            } else if let initBrNum = obj["initial_bitrate_kbps"] as? NSNumber, initBrNum.uint32Value >= 800 {
                targetBitrateKbps = initBrNum.uint32Value
            }
            if let initFpsNum = obj["initial_fps"] as? NSNumber, initFpsNum.uint32Value >= 15 {
                targetFps = initFpsNum.uint32Value
            }
            let rawMaxW = (obj["viewer_max_width"] as? NSNumber)?.intValue ?? 0
            let rawMaxH = (obj["viewer_max_height"] as? NSNumber)?.intValue ?? 0
            let isMobViewer = ["ios", "android", "mobile"].contains(activeViewerPlatform.lowercased())
            // Unlock full native resolution up to 4K/2K; scalePct governs dynamic GPU scaling cleanly.
            activeViewerMaxWidth = rawMaxW >= 640 ? min(rawMaxW, 3840) : 0
            activeViewerMaxHeight = rawMaxH >= 480 ? min(rawMaxH, 2160) : 0
            if let explicit = explicitCursorVisibilityForSession, explicit.sid == (sid ?? "") {
                captureShowsCursor = explicit.visible
            } else {
                // Mobile viewers default to virtual cursor mode; hide OS cursor until explicitly requested.
                captureShowsCursor = !isMobViewer
            }
            injector.resetSessionDiagnostics()
            frameCounterLock.lock()
            internalPushedFrames = 0
            lastPublishedFramesAt = 0
            frameCounterLock.unlock()
            pushedVideoFrames = 0
            preSessionMuteState = sys.isSystemMuted()
            hostMuted = preSessionMuteState ?? false
            MacHostDiagLog.write("session_started plat=\(activeViewerPlatform) route=\(activeRoute) codec=\(effectiveUseHevc ? "hevc" : "h264") rlnc=\(slidingRlncEnabled) br=\(targetBitrateKbps)kbps fps=\(targetFps) cursor=\(captureShowsCursor) axTrusted=\(sys.isAccessibilityGranted())")
            startScreenCaptureIfNeeded()
        } else if type == "qos_budget" {
            if let sid, let cur = activeSessionId, sid != cur {
                return
            }
            if let rlnc = obj["sliding_rlnc_enabled"] as? Bool {
                slidingRlncEnabled = rlnc
            }
            let nextBr = (obj["bitrate_kbps"] as? NSNumber)?.uint32Value ?? targetBitrateKbps
            let nextFps = (obj["fps"] as? NSNumber)?.uint32Value ?? targetFps
            let clampedBr = max(800, min(60_000, nextBr))
            let clampedFps = max(15, min(144, nextFps))
            let brChanged = (targetBitrateKbps != clampedBr)
            let fpsChanged = (targetFps != clampedFps)
            targetBitrateKbps = clampedBr
            targetFps = clampedFps
            let reason = (obj["reason"] as? String) ?? "-"
            MacHostDiagLog.write("qos_budget br=\(clampedBr)kbps fps=\(clampedFps) rlnc=\(slidingRlncEnabled) reason=\(reason)")
            if brChanged || fpsChanged {
                capturePipeline?.configureEncoder(
                    useHevc: effectiveUseHevc,
                    bitrateKbps: clampedBr,
                    fps: clampedFps,
                    preferSoftware: useSoftwareEncoder
                )
                if fpsChanged {
                    let fpsSnap = clampedFps
                    Task { [weak self] in
                        await self?.capturePipeline?.updateLiveStreamConfig(fps: fpsSnap, scalePct: nil, showsCursor: nil)
                    }
                }
            }
        } else if type == "quality_intent" {
            let nextBr = (obj["bitrate_kbps"] as? NSNumber)?.uint32Value ?? targetBitrateKbps
            let nextFps = (obj["fps"] as? NSNumber)?.uint32Value ?? targetFps
            let nextScale = (obj["scale_pct"] as? NSNumber)?.uint32Value ?? activeScalePct
            targetBitrateKbps = max(800, min(60_000, nextBr))
            targetFps = max(15, min(144, nextFps))
            activeScalePct = max(25, min(100, nextScale))
            MacHostDiagLog.write("quality_intent br=\(targetBitrateKbps)kbps fps=\(targetFps) scale=\(activeScalePct)% codec=\(effectiveUseHevc ? "hevc" : "h264")")
            capturePipeline?.configureEncoder(
                useHevc: effectiveUseHevc,
                bitrateKbps: targetBitrateKbps,
                fps: targetFps,
                preferSoftware: useSoftwareEncoder
            )
            let fpsSnap = targetFps
            let scaleSnap = activeScalePct
            Task { [weak self] in
                await self?.capturePipeline?.updateLiveStreamConfig(fps: fpsSnap, scalePct: scaleSnap, showsCursor: nil)
                self?.capturePipeline?.requestKeyframe(retriggerIfPending: true)
            }
            pushHostStatusSnapshot(width: activeWidth, height: activeHeight, privacyPaused: false)
        } else if type == "codec_switch" {
            let nextCodec = (obj["codec"] as? String)?.lowercased() ?? "h264"
            let reason = (obj["reason"] as? String) ?? ""
            if nextCodec == "hevc" {
                sessionCodecLockedToH264 = false
                negotiatedUseHevc = true
            } else {
                sessionCodecLockedToH264 = true
                negotiatedUseHevc = false
            }
            if let h = hostHandle {
                (effectiveUseHevc ? "hevc" : "h264").withCString { qlink_host_set_codec_name(h, $0) }
            }
            MacHostDiagLog.write("codec_switch to=\(effectiveUseHevc ? "hevc" : "h264") reason=\(reason)")
            capturePipeline?.configureEncoder(
                useHevc: effectiveUseHevc,
                bitrateKbps: targetBitrateKbps,
                fps: targetFps,
                preferSoftware: useSoftwareEncoder
            )
            capturePipeline?.requestKeyframe(retriggerIfPending: true)
            pushHostStatusSnapshot(width: activeWidth, height: activeHeight, privacyPaused: false)
        } else if type == "session_ended" {
            if let sid, let cur = activeSessionId, sid != cur {
                MacHostDiagLog.write("Ignoring stale session_ended for preempted sid=\(sid) (active=\(cur))")
                return
            }
            activeSessionId = nil
            explicitCursorVisibilityForSession = nil
            negotiatedUseHevc = false
            slidingRlncEnabled = false
            sessionCodecLockedToH264 = false
            activeScalePct = 100
            activeViewerName = nil
            sessionStartedAt = nil
            activeRoute = "-"
            viewerAudioEngine.resetForNewSession()
            performSessionCleanup(applyExitSecurityActions: true)
            Task { await stopScreenCaptureOnly() }
        }
    }

    private func performSessionCleanup(applyExitSecurityActions: Bool) {
        injector.releaseAllInputs()
        if privacyCurtain.isActive {
            privacyCurtain.hide()
        }
        restoreAllHardwareDisplayModes()
        if applyExitSecurityActions {
            if restoreMuteOnExit, let prevMute = preSessionMuteState {
                _ = sys.setSystemMuted(prevMute)
                hostMuted = sys.isSystemMuted()
            }
            if lockOnExit {
                _ = sys.lockScreen()
            }
        }
        preSessionMuteState = nil
        captureShowsCursor = true
    }

    private func startScreenCaptureIfNeeded() {
        guard let h = hostHandle else { return }
        let pipeline = capturePipeline ?? MacScreenCapturePipeline(
            onEncodedFrame: { [weak self] codec, keyframe, rtpTs, capDelta10us, encDelta10us, data in
                guard let self, let rawHost = self.hostHandle else { return }
                var rc: Int32 = 0
                data.withUnsafeBytes { rawBuf in
                    guard let base = rawBuf.bindMemory(to: UInt8.self).baseAddress else { return }
                    rc = qlink_host_push_video_nalu_v2(
                        rawHost,
                        codec,
                        keyframe,
                        rtpTs,
                        0,
                        capDelta10us,
                        encDelta10us,
                        0,
                        base,
                        data.count
                    )
                }
                if rc == 2 {
                    // Queue overflowed into dropping mode: emit one clean IDR to restore chain cleanly.
                    Task { @MainActor [weak self] in
                        self?.capturePipeline?.requestKeyframe()
                    }
                }
                let now = CFAbsoluteTimeGetCurrent()
                self.frameCounterLock.lock()
                self.internalPushedFrames &+= 1
                let count = self.internalPushedFrames
                let shouldPublish = (count <= 3) || (now - self.lastPublishedFramesAt >= 1.0)
                if shouldPublish { self.lastPublishedFramesAt = now }
                self.frameCounterLock.unlock()
                if count <= 3 {
                    MacHostDiagLog.write("pushed video frame #\(count) codec=\(codec) kf=\(keyframe) len=\(data.count) cap=\(Double(capDelta10us)/100.0)ms enc=\(Double(encDelta10us)/100.0)ms rc=\(rc)")
                }
                if shouldPublish {
                    Task { @MainActor [weak self] in
                        self?.pushedVideoFrames = count
                    }
                }
            },
            onAudioPcm: { [weak self] samples in
                guard let self, let rawHost = self.hostHandle else { return }
                samples.withUnsafeBufferPointer { buf in
                    guard let base = buf.baseAddress else { return }
                    _ = qlink_host_push_audio_pcm(rawHost, 48_000, 2, base, samples.count)
                }
            }
        )
        pipeline.onActiveCodecChanged = { [weak self] actualCodec in
            Task { @MainActor [weak self] in
                guard let self, let rawHost = self.hostHandle else { return }
                if actualCodec == "h264" && self.effectiveUseHevc {
                    self.sessionCodecLockedToH264 = true
                    self.negotiatedUseHevc = false
                }
                actualCodec.withCString { qlink_host_set_codec_name(rawHost, $0) }
                self.pushHostStatusSnapshot(width: self.activeWidth, height: self.activeHeight, privacyPaused: false)
            }
        }
        pipeline.onStreamError = { [weak self] errMsg in
            Task { @MainActor [weak self] in
                self?.lastError = "屏幕捕获中断（正在自动恢复）：\(errMsg)"
            }
        }
        pipeline.onStreamRecovered = { [weak self] descs in
            Task { @MainActor [weak self] in
                guard let self, let rawHost = self.hostHandle else { return }
                self.displays = descs
                self.lastError = nil
                if let jsonData = try? JSONEncoder().encode(descs),
                   let jsonStr = String(data: jsonData, encoding: .utf8) {
                    jsonStr.withCString { cJson in
                        qlink_host_set_displays_json(
                            rawHost,
                            cJson,
                            UInt32(min(self.activeDisplayIndex, max(0, descs.count - 1)))
                        )
                    }
                }
                self.capturePipeline?.requestKeyframe(retriggerIfPending: true)
            }
        }
        pipeline.onCaptureDimensionsChanged = { [weak self] w, hPx, dispId in
            guard let self else { return }
            self.injector.updateDisplayBounds(displayID: dispId)
            Task { @MainActor in
                self.activeWidth = w
                self.activeHeight = hPx
                self.pushHostStatusSnapshot(width: w, height: hPx, privacyPaused: false)
            }
        }
        capturePipeline = pipeline

        let idx = activeDisplayIndex
        let fps = targetFps
        let br = targetBitrateKbps
        let hevc = effectiveUseHevc
        let swEnc = useSoftwareEncoder
        let audio = captureSystemAudio
        let excludedIDs = Set(privacyCurtain.windowNumbers)
        let cursorVis = captureShowsCursor
        let vMaxW = activeViewerMaxWidth
        let vMaxH = activeViewerMaxHeight
        let scaleSnap = activeScalePct

        captureStartTask?.cancel()
        captureStartTask = Task {
            do {
                let descs = try await pipeline.start(
                    displayIndex: idx,
                    fps: fps,
                    bitrateKbps: br,
                    useHevc: hevc,
                    preferSoftware: swEnc,
                    captureAudio: audio,
                    excludedWindowIDs: excludedIDs,
                    showsCursor: cursorVis,
                    viewerMaxWidth: vMaxW,
                    viewerMaxHeight: vMaxH,
                    scalePct: scaleSnap
                )
                guard !Task.isCancelled else { return }
                await MainActor.run {
                    self.displays = descs
                    self.lastError = nil
                    if let jsonData = try? JSONEncoder().encode(descs),
                       let jsonStr = String(data: jsonData, encoding: .utf8) {
                        jsonStr.withCString { cJson in
                            qlink_host_set_displays_json(h, cJson, UInt32(min(idx, max(0, descs.count - 1))))
                        }
                    }
                    // Ensure latest cursor visibility is applied even if SET_CURSOR_VISIBLE arrived mid-startup
                    let latestCursor = self.captureShowsCursor
                    Task {
                        await pipeline.updateCursorVisibility(latestCursor)
                    }
                    pipeline.requestKeyframe()
                }
            } catch {
                guard !Task.isCancelled else { return }
                MacHostDiagLog.write("startScreenCaptureIfNeeded FAILED: \(error)")
                await MainActor.run {
                    self.lastError = "屏幕捕获失败：\(error.localizedDescription)"
                    self.lastHostActionFeedback = "屏幕捕获失败：请检查「设置 → 常规 → 屏幕录制权限」是否已授权"
                    self.refreshPermissions()
                }
            }
        }
    }

    private func stopScreenCaptureOnly() async {
        captureStartTask?.cancel()
        captureStartTask = nil
        await capturePipeline?.stop()
    }

    private func pushHostStatusSnapshot(width: UInt32, height: UInt32, privacyPaused: Bool) {
        guard let h = hostHandle else { return }
        let caps = UInt32(QLINK_MOBILE_CAP_TOUCH_INJECT) | UInt32(QLINK_MOBILE_CAP_AUDIO_CAPTURE)
        qlink_host_update_status(
            h,
            width,
            height,
            targetFps,
            targetBitrateKbps,
            0,
            privacyPaused,
            false,
            caps
        )
    }

    // MARK: - Remote Desktop Input & Host Command Dispatch

    private nonisolated func handleDesktopInput(
        kind: Int32,
        f0: Float,
        f1: Float,
        i0: Int32,
        i1: Int32,
        flag: Bool,
        arg: String
    ) {
        switch kind {
        case QLINK_DESKTOP_INPUT_MOUSE_ABS:
            injector.moveMouseAbs(nx: f0, ny: f1)
        case QLINK_DESKTOP_INPUT_MOUSE_REL:
            injector.moveMouseRel(dx: i0, dy: i1)
        case QLINK_DESKTOP_INPUT_MOUSE_BUTTON:
            injector.mouseButton(i0, pressed: flag)
        case QLINK_DESKTOP_INPUT_MOUSE_WHEEL:
            injector.mouseWheel(dx: i0, dy: i1)
        case QLINK_DESKTOP_INPUT_KEY:
            injector.keyEvent(vk: UInt32(bitPattern: i0), pressed: flag)
        case QLINK_DESKTOP_INPUT_HOST_CMD:
            Task { @MainActor in
                self.handleHostCommand(action: i0, enabled: flag, arg: arg)
            }
        default:
            break
        }
    }

    private func handleHostCommand(action: Int32, enabled: Bool, arg: String) {
        let trimmedArg = arg.trimmingCharacters(in: .whitespacesAndNewlines)

        switch action {
        case QLINK_HOST_ACTION_LOCK:
            switch sys.lockScreen() {
            case .success:
                lastHostActionFeedback = "已锁定本机 macOS 屏幕"
                DevTelemetry.log(level: "INFO", domain: "host.cmd", action: "lock_screen", outcome: "ok", phase: "CONNECTED")
            case .failure(let err):
                lastHostActionFeedback = err.message
                DevTelemetry.log(level: "WARN", domain: "host.cmd", action: "lock_screen", outcome: "fail", phase: "CONNECTED", data: ["error": err.message])
            }

        case QLINK_HOST_ACTION_PRIVACY_SCREEN:
            setPrivacyScreen(enabled: enabled, wallpaperId: trimmedArg.isEmpty ? nil : trimmedArg)
            DevTelemetry.log(
                level: "INFO",
                domain: "host.cmd",
                action: "privacy_screen",
                outcome: "ok",
                phase: "CONNECTED",
                data: ["enabled": enabled, "wallpaper": privacyWallpaperId]
            )

        case QLINK_HOST_ACTION_MUTE_HOST:
            if preSessionMuteState == nil {
                preSessionMuteState = sys.isSystemMuted()
            }
            setHostMuted(enabled)
            DevTelemetry.log(
                level: "INFO",
                domain: "host.cmd",
                action: "mute_host",
                outcome: "ok",
                phase: "CONNECTED",
                data: ["muted": enabled]
            )

        case QLINK_HOST_ACTION_RESTORE_MUTE_EXIT:
            restoreMuteOnExit = enabled

        case QLINK_HOST_ACTION_LOCK_ON_EXIT:
            lockOnExit = enabled

        case QLINK_HOST_ACTION_TURN_OFF_MONITOR:
            if enabled {
                let ok = sys.turnOffMonitor()
                lastHostActionFeedback = ok ? "已关闭本机显示器背光" : "关闭显示器失败"
            } else {
                _ = sys.wakeMonitor()
                lastHostActionFeedback = "已唤醒本机显示器"
            }

        case QLINK_HOST_ACTION_OPEN_TASK_MANAGER:
            let ok = sys.openActivityMonitor()
            lastHostActionFeedback = ok ? "已打开活动监视器" : "无法打开活动监视器"

        case QLINK_HOST_ACTION_LAUNCH_APP:
            switch sys.launchApplication(identifierOrPath: trimmedArg) {
            case .success:
                lastHostActionFeedback = "已启动应用：\(trimmedArg)"
            case .failure(let err):
                lastHostActionFeedback = err.message
                DevTelemetry.log(level: "WARN", domain: "host.cmd", action: "launch_app", outcome: "fail", phase: "CONNECTED", data: ["arg": trimmedArg, "error": err.message])
            }

        case QLINK_HOST_ACTION_REBOOT:
            switch sys.rebootHost() {
            case .success:
                lastHostActionFeedback = "正在执行系统重启..."
            case .failure(let err):
                lastHostActionFeedback = err.message
                DevTelemetry.log(level: "WARN", domain: "host.cmd", action: "reboot", outcome: "fail", phase: "CONNECTED", data: ["error": err.message])
            }

        case QLINK_HOST_ACTION_SHUTDOWN:
            switch sys.shutdownHost() {
            case .success:
                lastHostActionFeedback = "正在执行系统关机..."
            case .failure(let err):
                lastHostActionFeedback = err.message
                DevTelemetry.log(level: "WARN", domain: "host.cmd", action: "shutdown", outcome: "fail", phase: "CONNECTED", data: ["error": err.message])
            }

        case QLINK_HOST_ACTION_SWITCH_DISPLAY:
            if let idx = Int(trimmedArg) {
                switchCaptureDisplay(to: idx)
            }

        case QLINK_HOST_ACTION_SET_RESOLUTION:
            handleSetResolutionCommand(arg: trimmedArg)

        case QLINK_HOST_ACTION_SET_CURSOR_VISIBLE:
            explicitCursorVisibilityForSession = (activeSessionId ?? "", enabled)
            captureShowsCursor = enabled
            MacHostDiagLog.write("SET_CURSOR_VISIBLE enabled=\(enabled) axTrusted=\(sys.isAccessibilityGranted())")
            Task {
                await capturePipeline?.updateCursorVisibility(enabled)
            }

        case QLINK_HOST_ACTION_RELEASE_ALL_INPUT:
            injector.releaseAllInputs()

        case QLINK_HOST_ACTION_SEND_WOL:
            let parts = trimmedArg.split(separator: "@", maxSplits: 1).map(String.init)
            let mac = parts.first ?? ""
            let bcast = parts.count > 1 ? parts[1] : nil
            if !mac.isEmpty {
                Task {
                    try? await QlinkBridge.sendWol(mac: mac, broadcastIp: bcast)
                }
            }

        case QLINK_HOST_ACTION_UNLOCK_SESSION:
            let msg = "macOS 受 SIP 与 FileVault loginwindow 安全隔离限制，不支持远程免交互解锁锁屏，请在本机输入系统密码解锁。"
            lastHostActionFeedback = msg
            DevTelemetry.log(level: "WARN", domain: "host.cmd", action: "unlock_session", outcome: "unsupported_macos_sip", phase: "CONNECTED", data: ["detail": msg])

        case QLINK_HOST_ACTION_CREATE_VIRTUAL_DISPLAY,
             QLINK_HOST_ACTION_DESTROY_VIRTUAL_DISPLAY,
             QLINK_HOST_ACTION_CONFIGURE_VIRTUAL_DISPLAY:
            let msg = "macOS 被控端暂不支持虚拟显示器扩展（受系统 DriverKit 限制）"
            lastHostActionFeedback = msg
            DevTelemetry.log(level: "INFO", domain: "host.cmd", action: "virtual_display", outcome: "unsupported_macos", phase: "CONNECTED", data: ["detail": msg])

        default:
            break
        }
    }

    // MARK: - Display Resolution & Mode Helpers

    func applyResolution(displayIndex: Int? = nil, width: Int, height: Int, refreshHz: Int? = nil) {
        let idx = displayIndex ?? activeDisplayIndex
        let displayID = resolveDisplayID(forIndex: idx)
        if let matchedMode = findMatchingDisplayMode(displayID: displayID, width: width, height: height, refreshHz: refreshHz) {
            if originalDisplayModes[displayID] == nil, let orig = CGDisplayCopyDisplayMode(displayID) {
                originalDisplayModes[displayID] = orig
            }
            if CGDisplaySetDisplayMode(displayID, matchedMode, nil) == .success {
                lastHostActionFeedback = "已切换显示器分辨率为 \(width)×\(height)"
                Task {
                    await capturePipeline?.updateCaptureResolution(width: nil, height: nil, fps: refreshHz.map { UInt32($0) })
                    await refreshDisplaysMetadata()
                }
                return
            }
        }
        // Fallback: dynamically adjust ScreenCaptureKit stream output size
        lastHostActionFeedback = "已调整远控采集分辨率为 \(width)×\(height)"
        Task {
            await capturePipeline?.updateCaptureResolution(width: width, height: height, fps: refreshHz.map { UInt32($0) })
        }
    }

    func restoreResolution(displayIndex: Int? = nil) {
        let idx = displayIndex ?? activeDisplayIndex
        let displayID = resolveDisplayID(forIndex: idx)
        if let orig = originalDisplayModes.removeValue(forKey: displayID) {
            _ = CGDisplaySetDisplayMode(displayID, orig, nil)
        }
        lastHostActionFeedback = "已恢复原生显示分辨率"
        Task {
            await capturePipeline?.updateCaptureResolution(width: nil, height: nil)
            await refreshDisplaysMetadata()
        }
    }

    private func handleSetResolutionCommand(arg: String) {
        let low = arg.lowercased()
        if low == "restore" || low == "follow" {
            restoreResolution()
            return
        }
        if let colonIdx = arg.firstIndex(of: ":") {
            let left = String(arg[..<colonIdx]).trimmingCharacters(in: .whitespacesAndNewlines)
            let right = String(arg[arg.index(after: colonIdx)...]).trimmingCharacters(in: .whitespacesAndNewlines)
            let targetIdx = Int(left)
            if right.lowercased() == "restore" || right.lowercased() == "follow" {
                restoreResolution(displayIndex: targetIdx)
                return
            }
            if let parsed = parseWidthHeightHz(right) {
                applyResolution(displayIndex: targetIdx, width: parsed.width, height: parsed.height, refreshHz: parsed.hz)
                return
            }
        }
        if let parsed = parseWidthHeightHz(arg) {
            applyResolution(displayIndex: nil, width: parsed.width, height: parsed.height, refreshHz: parsed.hz)
        }
    }

    private func parseWidthHeightHz(_ raw: String) -> (width: Int, height: Int, hz: Int?)? {
        let parts = raw.split(separator: "@", maxSplits: 1).map(String.init)
        let dims = parts[0].lowercased().split(separator: "x").map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }
        guard dims.count == 2, let w = Int(dims[0]), let h = Int(dims[1]), w >= 640, h >= 480 else {
            return nil
        }
        let hz = parts.count > 1 ? Int(parts[1].trimmingCharacters(in: .whitespacesAndNewlines)) : nil
        return (w, h, hz)
    }

    private func resolveDisplayID(forIndex index: Int) -> CGDirectDisplayID {
        var count: UInt32 = 0
        guard CGGetActiveDisplayList(0, nil, &count) == .success, count > 0 else {
            return CGMainDisplayID()
        }
        var list = [CGDirectDisplayID](repeating: 0, count: Int(count))
        guard CGGetActiveDisplayList(count, &list, &count) == .success else {
            return CGMainDisplayID()
        }
        let clamped = max(0, min(index, list.count - 1))
        return list[clamped]
    }

    private func findMatchingDisplayMode(
        displayID: CGDirectDisplayID,
        width: Int,
        height: Int,
        refreshHz: Int?
    ) -> CGDisplayMode? {
        guard let modes = CGDisplayCopyAllDisplayModes(displayID, nil) as? [CGDisplayMode] else {
            return nil
        }
        let candidates = modes.filter { ($0.width == width && $0.height == height) || ($0.pixelWidth == width && $0.pixelHeight == height) }
        guard !candidates.isEmpty else { return nil }
        if let refreshHz {
            if let exactHz = candidates.first(where: { Int($0.refreshRate.rounded()) == refreshHz }) {
                return exactHz
            }
        }
        return candidates.first(where: { $0.isUsableForDesktopGUI() }) ?? candidates.first
    }

    private func restoreAllHardwareDisplayModes() {
        for (dispID, origMode) in originalDisplayModes {
            _ = CGDisplaySetDisplayMode(dispID, origMode, nil)
        }
        originalDisplayModes.removeAll()
    }

    private func refreshDisplaysMetadata() async {
        guard let h = hostHandle,
              let content = try? await SCShareableContent.excludingDesktopWindows(false, onScreenWindowsOnly: true) else {
            return
        }
        let descs = MacScreenCapturePipeline.buildDisplayDescriptors(from: content.displays)
        displays = descs
        if let jsonData = try? JSONEncoder().encode(descs),
           let jsonStr = String(data: jsonData, encoding: .utf8) {
            jsonStr.withCString { cJson in
                qlink_host_set_displays_json(h, cJson, UInt32(min(activeDisplayIndex, max(0, descs.count - 1))))
            }
        }
    }

    // MARK: - Clipboard Sync (Respects ClipboardMode Policy)

    private func startClipboardPolling() {
        clipboardTimer?.invalidate()
        lastClipboardChangeCount = NSPasteboard.general.changeCount
        clipboardTimer = Timer.scheduledTimer(withTimeInterval: 0.7, repeats: true) { [weak self] _ in
            Task { @MainActor [weak self] in
                guard let self, self.activeViewerName != nil, let h = self.hostHandle else { return }
                let mode = self.clipboardMode
                guard mode == QlinkHostClipboardMode.bidirectional || mode == QlinkHostClipboardMode.sendOnly else {
                    return
                }
                let pb = NSPasteboard.general
                guard pb.changeCount != self.lastClipboardChangeCount else { return }
                self.lastClipboardChangeCount = pb.changeCount
                if let str = pb.string(forType: .string), !str.isEmpty, str != self.lastRemoteClipboard {
                    if self.blockSensitiveClipboard && Self.looksSensitiveClipboard(str) {
                        return
                    }
                    str.withCString { qlink_host_send_clipboard(h, $0) }
                }
            }
        }
    }

    private func applyRemoteClipboard(_ text: String) {
        guard !text.isEmpty else { return }
        guard clipboardMode == QlinkHostClipboardMode.bidirectional || clipboardMode == QlinkHostClipboardMode.receiveOnly else {
            return
        }
        if blockSensitiveClipboard && Self.looksSensitiveClipboard(text) {
            return
        }
        lastRemoteClipboard = text
        let pb = NSPasteboard.general
        pb.clearContents()
        pb.setString(text, forType: .string)
        lastClipboardChangeCount = pb.changeCount
    }

    private static func looksSensitiveClipboard(_ text: String) -> Bool {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        if trimmed.contains("BEGIN PRIVATE KEY")
            || trimmed.contains("BEGIN RSA PRIVATE KEY")
            || trimmed.contains("BEGIN OPENSSH PRIVATE KEY")
            || trimmed.hasPrefix("ghp_")
            || trimmed.hasPrefix("sk-")
            || trimmed.hasPrefix("QLT1.") {
            return true
        }
        if trimmed.count >= 16 && trimmed.count <= 24 && trimmed.allSatisfy({ $0.isNumber || $0 == " " || $0 == "-" }) {
            let digits = trimmed.filter(\.isNumber)
            if digits.count >= 13 && digits.count <= 19 {
                return true
            }
        }
        return false
    }
}
#endif
