import SwiftUI
import UIKit

enum IOSRemoteTargetProfile: Equatable {
    case desktopWin
    case mobileControl
    case mobileAssistView
}

enum IOSMobileOrientationLock: Int, CaseIterable {
    case autoFollow = 0
    case lockPortrait = 1
    case lockLandscape = 2

    var label: String {
        switch self {
        case .autoFollow: return "自动跟随被控端"
        case .lockPortrait: return "锁定竖屏"
        case .lockLandscape: return "锁定横屏"
        }
    }
}

struct IOSTouchPointNorm {
    let id: Int
    let x: Float
    let y: Float
    let pressure: Float
}

enum IOSMobileWireCodec {
    static let actionDown = 0
    static let actionMove = 1
    static let actionUp = 2
    static let actionCancel = 3

    @MainActor
    static func sendMobileAction(bridge: QlinkBridge, actionName: String, enabled: Bool = true) {
        let wire = actionName.hasPrefix("mobile:") ? actionName : "mobile:\(actionName)"
        bridge.sendHostCommand(action: 0, enabled: enabled, arg: wire)
    }

    @MainActor
    static func sendMultiTouch(
        bridge: QlinkBridge,
        action: Int,
        actionIndex: Int,
        seq: Int,
        pointers: [IOSTouchPointNorm]
    ) {
        guard !pointers.isEmpty else { return }
        var body = "mobile:touch:\(action),\(actionIndex),\(seq)|"
        for (idx, p) in pointers.prefix(10).enumerated() {
            if idx > 0 { body.append(";") }
            let cx = min(max(p.x, 0), 1)
            let cy = min(max(p.y, 0), 1)
            let cp = min(max(p.pressure, 0), 1)
            body.append(String(format: "%d,%.4f,%.4f,%.2f", p.id, cx, cy, cp))
        }
        bridge.sendHostCommand(action: 0, enabled: true, arg: body)
    }
}

/// Native UIKit 10-finger direct multi-touch passthrough layer for iOS controlling Android phones.
/// - Passes 2-finger pinch/zoom/rotate straight through to remote Android apps.
/// - Avoids outer 18pt system edge-swipe deadzone so iOS system navigation never conflicts.
/// - Supports optional 2-finger parallel swipe shortcuts (left=Back, up=Home, down=Notifications).
struct IOSMobileDirectTouchOverlay: UIViewRepresentable {
    let bridge: QlinkBridge
    let videoAspect: CGFloat
    let twoFingerNavEnabled: Bool
    let onUserActivity: () -> Void

    func makeUIView(context: Context) -> MobileDirectTouchUIView {
        let v = MobileDirectTouchUIView()
        v.backgroundColor = .clear
        v.isMultipleTouchEnabled = true
        v.bridge = bridge
        v.videoAspect = videoAspect
        v.twoFingerNavEnabled = twoFingerNavEnabled
        v.onUserActivity = onUserActivity
        return v
    }

    func updateUIView(_ uiView: MobileDirectTouchUIView, context: Context) {
        uiView.bridge = bridge
        uiView.videoAspect = videoAspect
        uiView.twoFingerNavEnabled = twoFingerNavEnabled
        uiView.onUserActivity = onUserActivity
    }
}

final class MobileDirectTouchUIView: UIView {
    weak var bridge: QlinkBridge?
    var videoAspect: CGFloat = 9.0 / 19.5
    var twoFingerNavEnabled: Bool = true
    var onUserActivity: (() -> Void)?

    private var activeTouches: [ObjectIdentifier: Int] = [:]
    private var nextSlot: Int = 0
    private var seq: Int = 0
    private var lastMoveSendTs: CFTimeInterval = 0
    private var twoFingerStartCenter: CGPoint?
    private var twoFingerStartDist: CGFloat = 0
    private var twoFingerNavFired: Bool = false

    private func fittedVideoRect() -> CGRect {
        let bw = max(bounds.width, 1)
        let bh = max(bounds.height, 1)
        let safeAspect = min(max(videoAspect, 0.3), 3.5)
        let boxAspect = bw / bh
        if boxAspect > safeAspect {
            let h = bh
            let w = h * safeAspect
            return CGRect(x: (bw - w) / 2, y: 0, width: w, height: h)
        } else {
            let w = bw
            let h = w / safeAspect
            return CGRect(x: 0, y: (bh - h) / 2, width: w, height: h)
        }
    }

    private func normPointers(from touches: Set<UITouch>) -> [IOSTouchPointNorm] {
        let rect = fittedVideoRect()
        var out: [IOSTouchPointNorm] = []
        for t in touches {
            let key = ObjectIdentifier(t)
            let slot: Int
            if let existing = activeTouches[key] {
                slot = existing
            } else {
                slot = nextSlot
                nextSlot += 1
                activeTouches[key] = slot
            }
            let pt = t.location(in: self)
            let nx = Float(min(max((pt.x - rect.minX) / max(rect.width, 1), 0), 1))
            let ny = Float(min(max((pt.y - rect.minY) / max(rect.height, 1), 0), 1))
            let pr: Float = t.maximumPossibleForce > 0
                ? Float(min(max(t.force / t.maximumPossibleForce, 0.1), 1.0))
                : 1.0
            out.append(IOSTouchPointNorm(id: slot, x: nx, y: ny, pressure: pr))
        }
        return out
    }

    override func touchesBegan(_ touches: Set<UITouch>, with event: UIEvent?) {
        guard let bridge else { return }
        onUserActivity?()
        if activeTouches.isEmpty {
            nextSlot = 0
            twoFingerNavFired = false
            twoFingerStartCenter = nil
        }
        let all = event?.allTouches?.filter { $0.phase != .ended && $0.phase != .cancelled } ?? touches
        let pts = normPointers(from: all)
        seq &+= 1
        IOSMobileWireCodec.sendMultiTouch(
            bridge: bridge,
            action: IOSMobileWireCodec.actionDown,
            actionIndex: 0,
            seq: seq,
            pointers: pts
        )
    }

    override func touchesMoved(_ touches: Set<UITouch>, with event: UIEvent?) {
        guard let bridge else { return }
        let live = event?.allTouches?.filter { $0.phase != .ended && $0.phase != .cancelled } ?? touches
        if twoFingerNavEnabled && live.count == 2 && !twoFingerNavFired {
            let arr = Array(live)
            let p0 = arr[0].location(in: self)
            let p1 = arr[1].location(in: self)
            let center = CGPoint(x: (p0.x + p1.x) * 0.5, y: (p0.y + p1.y) * 0.5)
            let dist = hypot(p0.x - p1.x, p0.y - p1.y)
            if let start = twoFingerStartCenter {
                let distDelta = abs(dist - twoFingerStartDist)
                let dx = center.x - start.x
                let dy = center.y - start.y
                if distDelta < 38 {
                    let trigger: String?
                    if dx < -78 && abs(dx) > abs(dy) * 1.4 {
                        trigger = "nav_back"
                    } else if dy < -78 && abs(dy) > abs(dx) * 1.4 {
                        trigger = "nav_home"
                    } else if dy > 78 && abs(dy) > abs(dx) * 1.4 {
                        trigger = "notifications"
                    } else {
                        trigger = nil
                    }
                    if let act = trigger {
                        twoFingerNavFired = true
                        let pts = normPointers(from: live)
                        seq &+= 1
                        IOSMobileWireCodec.sendMultiTouch(
                            bridge: bridge,
                            action: IOSMobileWireCodec.actionCancel,
                            actionIndex: 0,
                            seq: seq,
                            pointers: pts
                        )
                        IOSMobileWireCodec.sendMobileAction(bridge: bridge, actionName: act)
                        return
                    }
                }
            } else {
                twoFingerStartCenter = center
                twoFingerStartDist = dist
            }
        } else if live.count != 2 {
            twoFingerStartCenter = nil
        }

        if twoFingerNavFired { return }
        let now = CACurrentMediaTime()
        guard now - lastMoveSendTs >= 0.016 else { return }
        lastMoveSendTs = now
        let pts = normPointers(from: live)
        seq &+= 1
        IOSMobileWireCodec.sendMultiTouch(
            bridge: bridge,
            action: IOSMobileWireCodec.actionMove,
            actionIndex: 0,
            seq: seq,
            pointers: pts
        )
    }

    override func touchesEnded(_ touches: Set<UITouch>, with event: UIEvent?) {
        finishTouches(touches, event: event, cancelled: false)
    }

    override func touchesCancelled(_ touches: Set<UITouch>, with event: UIEvent?) {
        finishTouches(touches, event: event, cancelled: true)
    }

    private func finishTouches(_ touches: Set<UITouch>, event: UIEvent?, cancelled: Bool) {
        guard let bridge else { return }
        let all = event?.allTouches ?? touches
        let remaining = all.filter { $0.phase != .ended && $0.phase != .cancelled }
        let pts = normPointers(from: all)
        for t in touches {
            activeTouches.removeValue(forKey: ObjectIdentifier(t))
        }
        if remaining.isEmpty {
            activeTouches.removeAll()
            twoFingerStartCenter = nil
        }
        if twoFingerNavFired {
            if remaining.isEmpty { twoFingerNavFired = false }
            return
        }
        let act = cancelled
            ? IOSMobileWireCodec.actionCancel
            : (remaining.isEmpty ? IOSMobileWireCodec.actionUp : IOSMobileWireCodec.actionMove)
        seq &+= 1
        IOSMobileWireCodec.sendMultiTouch(
            bridge: bridge,
            action: act,
            actionIndex: 0,
            seq: seq,
            pointers: pts
        )
    }
}

/// Floating LiquidGlass virtual navigation & collaboration capsule for iOS controlling a mobile device.
struct IOSMobileNavCapsuleBar: View {
    @ObservedObject var bridge: QlinkBridge
    @ObservedObject var store: RemoteSessionStore
    let targetProfile: IOSRemoteTargetProfile
    let isLandscape: Bool
    let onToggleMic: () -> Void
    let onOpenDrawer: () -> Void
    let onOpenFiles: () -> Void
    let onClearAnnotations: () -> Void
    let onUserActivity: () -> Void

    var body: some View {
        let isAssistView = targetProfile == .mobileAssistView
        let highlightAssist = isAssistView || store.isAssistSession

        if store.mobileNavCollapsed {
            Button {
                onUserActivity()
                withAnimation(.spring(response: 0.28, dampingFraction: 0.84)) {
                    store.mobileNavCollapsed = false
                }
            } label: {
                HStack(spacing: 5) {
                    Image(systemName: isAssistView ? "pencil.tip.crop.circle" : "iphone")
                        .font(.system(size: 13, weight: .semibold))
                        .foregroundStyle(Color(red: 0.30, green: 0.64, blue: 1.0))
                    Text("导航")
                        .font(.system(size: 11.5, weight: .semibold))
                        .foregroundStyle(.white)
                }
                .padding(.horizontal, 12)
                .padding(.vertical, 8)
                .background(Color(red: 0.08, green: 0.11, blue: 0.16).opacity(0.84), in: Capsule())
                .overlay(Capsule().stroke(Color.white.opacity(0.24), lineWidth: 0.8))
            }
            .buttonStyle(.plain)
        } else {
            let content = Group {
                if isAssistView {
                    navButton(icon: "pencil.tip", label: "标注", active: store.annotateMode, accent: Color(red: 1.0, green: 0.42, blue: 0.34)) {
                        onUserActivity()
                        store.annotateMode.toggle()
                    }
                    if store.annotateMode {
                        navButton(icon: "trash", label: "清屏") {
                            onUserActivity()
                            onClearAnnotations()
                        }
                    }
                    navButton(icon: store.micActive ? "mic.fill" : "mic.slash", label: store.micActive ? "通话中" : "语音", active: store.micActive, accent: .green) {
                        onUserActivity()
                        onToggleMic()
                    }
                    navButton(icon: "folder", label: "文件") {
                        onUserActivity()
                        onOpenFiles()
                    }
                    navButton(icon: "slider.horizontal.3", label: "更多") {
                        onUserActivity()
                        onOpenDrawer()
                    }
                    navButton(icon: "chevron.down", label: "收起") {
                        onUserActivity()
                        withAnimation(.spring(response: 0.28, dampingFraction: 0.84)) {
                            store.mobileNavCollapsed = true
                        }
                    }
                } else {
                    navButton(icon: "chevron.left", label: "返回") {
                        onUserActivity()
                        IOSMobileWireCodec.sendMobileAction(bridge: bridge, actionName: "nav_back")
                    }
                    navButton(icon: "circle", label: "主页") {
                        onUserActivity()
                        IOSMobileWireCodec.sendMobileAction(bridge: bridge, actionName: "nav_home")
                    }
                    navButton(icon: "square.on.square", label: "多任务") {
                        onUserActivity()
                        IOSMobileWireCodec.sendMobileAction(bridge: bridge, actionName: "nav_recents")
                    }
                    navButton(icon: "bell", label: "通知") {
                        onUserActivity()
                        IOSMobileWireCodec.sendMobileAction(bridge: bridge, actionName: "notifications")
                    }
                    navButton(icon: "keyboard", label: "输入", active: store.mobileTextBarOpen) {
                        onUserActivity()
                        store.mobileTextBarOpen.toggle()
                    }
                    if highlightAssist {
                        navButton(icon: store.micActive ? "mic.fill" : "mic.slash", label: "语音", active: store.micActive, accent: .green) {
                            onUserActivity()
                            onToggleMic()
                        }
                        navButton(icon: "pencil.tip", label: "标注", active: store.annotateMode, accent: Color(red: 1.0, green: 0.42, blue: 0.34)) {
                            onUserActivity()
                            store.annotateMode.toggle()
                        }
                    }
                    navButton(icon: "slider.horizontal.3", label: "更多") {
                        onUserActivity()
                        onOpenDrawer()
                    }
                    navButton(icon: isLandscape ? "chevron.right" : "chevron.down", label: "收起") {
                        onUserActivity()
                        withAnimation(.spring(response: 0.28, dampingFraction: 0.84)) {
                            store.mobileNavCollapsed = true
                        }
                    }
                }
            }

            Group {
                if isLandscape {
                    VStack(spacing: 6) { content }
                        .padding(.horizontal, 6)
                        .padding(.vertical, 10)
                } else {
                    HStack(spacing: 4) { content }
                        .padding(.horizontal, 10)
                        .padding(.vertical, 7)
                }
            }
            .background(Color(red: 0.08, green: 0.10, blue: 0.15).opacity(0.88), in: RoundedRectangle(cornerRadius: 24, style: .continuous))
            .overlay(RoundedRectangle(cornerRadius: 24, style: .continuous).stroke(Color.white.opacity(0.22), lineWidth: 0.9))
            .shadow(color: .black.opacity(0.35), radius: 12, y: 4)
        }
    }

    private func navButton(
        icon: String,
        label: String,
        active: Bool = false,
        accent: Color = Color(red: 0.24, green: 0.55, blue: 1.0),
        action: @escaping () -> Void
    ) -> some View {
        Button(action: action) {
            VStack(spacing: 2) {
                Image(systemName: icon)
                    .font(.system(size: 15, weight: .semibold))
                Text(label)
                    .font(.system(size: 9.5, weight: .medium))
                    .lineLimit(1)
            }
            .foregroundStyle(active ? accent : Color.white.opacity(0.92))
            .padding(.horizontal, 7)
            .padding(.vertical, 5)
            .background(active ? accent.opacity(0.22) : Color.clear, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
        }
        .buttonStyle(.plain)
    }
}

/// Lightweight native iOS IME text passthrough bar for phone-to-phone typing.
struct IOSMobileInlineTextBar: View {
    @ObservedObject var bridge: QlinkBridge
    let onDismiss: () -> Void
    @State private var draft = ""
    @FocusState private var focused: Bool

    var body: some View {
        HStack(spacing: 8) {
            Button {
                IOSMobileWireCodec.sendMobileAction(bridge: bridge, actionName: "key_backspace")
            } label: {
                Image(systemName: "delete.left")
                    .font(.system(size: 16, weight: .medium))
                    .foregroundStyle(.white.opacity(0.86))
                    .frame(width: 32, height: 32)
            }
            .buttonStyle(.plain)

            TextField("输入文字直接发送到对方手机…", text: $draft)
                .focused($focused)
                .submitLabel(.send)
                .onSubmit { sendDraft() }
                .foregroundStyle(.white)
                .padding(.horizontal, 10)
                .padding(.vertical, 8)
                .background(Color.black.opacity(0.35), in: RoundedRectangle(cornerRadius: 10, style: .continuous))

            Button("发送") { sendDraft() }
                .font(.system(size: 13, weight: .semibold))
                .foregroundStyle(.white)
                .padding(.horizontal, 12)
                .padding(.vertical, 8)
                .background(draft.isEmpty ? Color.blue.opacity(0.4) : Color.blue, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                .disabled(draft.isEmpty)

            Button(action: onDismiss) {
                Image(systemName: "xmark")
                    .font(.system(size: 14, weight: .semibold))
                    .foregroundStyle(.white.opacity(0.75))
                    .frame(width: 30, height: 30)
            }
            .buttonStyle(.plain)
        }
        .padding(.horizontal, 10)
        .padding(.vertical, 8)
        .background(Color(red: 0.08, green: 0.11, blue: 0.16).opacity(0.94), in: RoundedRectangle(cornerRadius: 18, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 18, style: .continuous).stroke(Color.white.opacity(0.2), lineWidth: 0.8))
        .padding(.horizontal, 12)
        .padding(.bottom, 8)
        .onAppear { focused = true }
    }

    private func sendDraft() {
        guard !draft.isEmpty else { return }
        bridge.sendText(draft)
        draft = ""
    }
}

/// Top compact status capsule for mobile-to-mobile sessions.
struct IOSMobileRemoteTopHud: View {
    let targetName: String
    @ObservedObject var bridge: QlinkBridge
    @ObservedObject var store: RemoteSessionStore
    let targetProfile: IOSRemoteTargetProfile
    let onExitLocalZoom: () -> Void
    let onOpenDrawer: () -> Void
    let onExit: () -> Void

    var body: some View {
        let rtt = Int(bridge.telemetry.rttMs)
        VStack(spacing: 6) {
            HStack(spacing: 8) {
                Circle()
                    .fill(rtt > 0 && rtt <= 85 ? Color.green : Color.orange)
                    .frame(width: 7, height: 7)
                Text(targetName)
                    .font(.system(size: 12, weight: .semibold))
                    .foregroundStyle(.white)
                    .lineLimit(1)
                    .frame(maxWidth: 120, alignment: .leading)
                Text(rtt > 0 ? "\(rtt)ms · \(bridge.telemetry.routeName)" : bridge.telemetry.routeName)
                    .font(.system(size: 11))
                    .foregroundStyle(Color.white.opacity(0.75))
                if targetProfile == .mobileAssistView {
                    Text("观看协作")
                        .font(.system(size: 10.5, weight: .semibold))
                        .foregroundStyle(Color(red: 0.48, green: 0.75, blue: 1.0))
                        .padding(.horizontal, 7)
                        .padding(.vertical, 2)
                        .background(Color.blue.opacity(0.24), in: Capsule())
                }
                Button(action: onOpenDrawer) {
                    Image(systemName: "ellipsis")
                        .font(.system(size: 14, weight: .semibold))
                        .foregroundStyle(.white)
                }
                .buttonStyle(.plain)
                Button(action: onExit) {
                    Image(systemName: "power")
                        .font(.system(size: 13, weight: .bold))
                        .foregroundStyle(Color(red: 1.0, green: 0.42, blue: 0.34))
                }
                .buttonStyle(.plain)
            }
            .padding(.horizontal, 12)
            .padding(.vertical, 6)
            .background(Color(red: 0.07, green: 0.09, blue: 0.14).opacity(0.78), in: Capsule())
            .overlay(Capsule().stroke(Color.white.opacity(0.2), lineWidth: 0.8))

            if store.mobileLocalZoomMode {
                Button(action: onExitLocalZoom) {
                    HStack(spacing: 5) {
                        Image(systemName: "magnifyingglass")
                            .font(.system(size: 11, weight: .semibold))
                        Text("局部放大视角已开启 · 双指缩放本地画面 · 点此恢复直触")
                            .font(.system(size: 11, weight: .medium))
                    }
                    .foregroundStyle(.white)
                    .padding(.horizontal, 12)
                    .padding(.vertical, 5)
                    .background(Color.blue.opacity(0.88), in: Capsule())
                }
                .buttonStyle(.plain)
            }
        }
        .padding(.top, 6)
    }
}

/// Frosted privacy banner shown when hosted phone pauses screen sharing or enters a FLAG_SECURE bank/password page.
struct IOSMobilePrivacyStatusOverlay: View {
    let privacyPaused: Bool
    let secureBlocked: Bool

    var body: some View {
        if privacyPaused || secureBlocked {
            ZStack {
                Color(red: 0.05, green: 0.07, blue: 0.12).opacity(0.86).ignoresSafeArea()
                VStack(spacing: 10) {
                    Image(systemName: privacyPaused ? "eye.slash.fill" : "checkmark.shield.fill")
                        .font(.system(size: 32))
                        .foregroundStyle(Color(red: 1.0, green: 0.82, blue: 0.40))
                    Text(privacyPaused ? "对方已暂时隐藏屏幕" : "对方正在隐私安全界面")
                        .font(.system(size: 16, weight: .bold))
                        .foregroundStyle(.white)
                    Text(privacyPaused
                         ? "被控手机主动开启了隐私遮罩，待对方点击恢复后画面将自动继续。"
                         : "系统已自动保护密码/支付等敏感页面，待对方离开该界面后画面自动恢复。")
                        .font(.system(size: 13))
                        .foregroundStyle(.white.opacity(0.74))
                        .multilineTextAlignment(.center)
                }
                .padding(24)
                .background(Color(red: 0.10, green: 0.13, blue: 0.20), in: RoundedRectangle(cornerRadius: 22, style: .continuous))
                .overlay(RoundedRectangle(cornerRadius: 22, style: .continuous).stroke(Color.white.opacity(0.2), lineWidth: 0.8))
                .padding(.horizontal, 28)
            }
        }
    }
}

/// Target-Adaptive Mobile Action Sheet for iOS (hides all PC-only controls).
struct IOSMobileRemoteActionSheet: View {
    @ObservedObject var bridge: QlinkBridge
    @ObservedObject var store: RemoteSessionStore
    let targetProfile: IOSRemoteTargetProfile
    let onToggleSound: () -> Void
    let onToggleMic: () -> Void
    let onOpenFiles: () -> Void
    let onResetLocalZoom: () -> Void
    let onExitRemote: () -> Void
    let onClose: () -> Void

    var body: some View {
        let isControl = targetProfile == .mobileControl
        ScrollView(showsIndicators: false) {
            VStack(alignment: .leading, spacing: 14) {
                HStack {
                    Text(isControl ? "手机远控设置" : "协助观看设置")
                        .font(.system(size: 16.5, weight: .bold))
                        .foregroundStyle(.white)
                    Spacer()
                    Button(action: onClose) {
                        Image(systemName: "xmark")
                            .font(.system(size: 14, weight: .semibold))
                            .foregroundStyle(.white.opacity(0.75))
                    }
                    .buttonStyle(.plain)
                }

                HStack(spacing: 8) {
                    tile(icon: store.soundEnabled ? "speaker.wave.2.fill" : "speaker.slash.fill", label: store.soundEnabled ? "声音开" : "已静音", active: store.soundEnabled, action: onToggleSound)
                    tile(icon: store.micActive ? "mic.fill" : "mic.slash", label: store.micActive ? "通话中" : "语音对讲", active: store.micActive, action: onToggleMic)
                    tile(icon: "pencil.tip", label: store.annotateMode ? "退出标注" : "画笔标注", active: store.annotateMode) {
                        store.annotateMode.toggle()
                        onClose()
                    }
                    tile(icon: "magnifyingglass", label: store.mobileLocalZoomMode ? "恢复直触" : "局部放大", active: store.mobileLocalZoomMode) {
                        store.mobileLocalZoomMode.toggle()
                        if !store.mobileLocalZoomMode { onResetLocalZoom() }
                        onClose()
                    }
                }

                if isControl {
                    Text("手机快捷按键")
                        .font(.system(size: 12, weight: .medium))
                        .foregroundStyle(.white.opacity(0.62))
                    HStack(spacing: 8) {
                        tile(icon: "speaker.plus", label: "音量+", active: false) {
                            IOSMobileWireCodec.sendMobileAction(bridge: bridge, actionName: "vol_up")
                        }
                        tile(icon: "speaker.minus", label: "音量-", active: false) {
                            IOSMobileWireCodec.sendMobileAction(bridge: bridge, actionName: "vol_down")
                        }
                        tile(icon: "camera.viewfinder", label: "截屏", active: false) {
                            IOSMobileWireCodec.sendMobileAction(bridge: bridge, actionName: "screenshot")
                            onClose()
                        }
                        tile(icon: "lock.fill", label: "锁屏", active: false) {
                            IOSMobileWireCodec.sendMobileAction(bridge: bridge, actionName: "lock")
                            onClose()
                        }
                    }
                }

                Text("画面方向")
                    .font(.system(size: 12, weight: .medium))
                    .foregroundStyle(.white.opacity(0.62))
                HStack(spacing: 8) {
                    ForEach(IOSMobileOrientationLock.allCases, id: \.rawValue) { mode in
                        let sel = store.mobileOrientationLock == mode
                        Button {
                            store.mobileOrientationLock = mode
                        } label: {
                            Text(mode.label)
                                .font(.system(size: 11.5, weight: sel ? .semibold : .regular))
                                .foregroundStyle(sel ? Color(red: 0.48, green: 0.75, blue: 1.0) : .white.opacity(0.86))
                                .frame(maxWidth: .infinity)
                                .padding(.vertical, 9)
                                .background(sel ? Color.blue.opacity(0.24) : Color.white.opacity(0.09), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                                .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).stroke(sel ? Color.blue : Color.white.opacity(0.14), lineWidth: 0.9))
                        }
                        .buttonStyle(.plain)
                    }
                }

                if isControl {
                    Toggle(isOn: $store.mobileTwoFingerNav) {
                        VStack(alignment: .leading, spacing: 2) {
                            Text("双指快捷导航手势")
                                .font(.system(size: 13.5, weight: .medium))
                                .foregroundStyle(.white)
                            Text("双指左滑返回 · 双指上滑主页 · 双指下滑通知栏")
                                .font(.system(size: 11))
                                .foregroundStyle(.white.opacity(0.58))
                        }
                    }
                    .tint(.blue)
                }

                HStack(spacing: 10) {
                    Button {
                        onClose()
                        onOpenFiles()
                    } label: {
                        Label("文件互传", systemImage: "folder")
                            .font(.system(size: 13, weight: .medium))
                            .foregroundStyle(.white)
                            .frame(maxWidth: .infinity)
                            .padding(.vertical, 10)
                            .background(Color.white.opacity(0.12), in: RoundedRectangle(cornerRadius: 13, style: .continuous))
                    }
                    .buttonStyle(.plain)

                    Button {
                        onClose()
                        onExitRemote()
                    } label: {
                        Label("断开连接", systemImage: "power")
                            .font(.system(size: 13, weight: .semibold))
                            .foregroundStyle(.white)
                            .frame(maxWidth: .infinity)
                            .padding(.vertical, 10)
                            .background(Color.red.opacity(0.88), in: RoundedRectangle(cornerRadius: 13, style: .continuous))
                    }
                    .buttonStyle(.plain)
                }
            }
            .padding(16)
        }
    }

    private func tile(icon: String, label: String, active: Bool, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            VStack(spacing: 5) {
                Image(systemName: icon)
                    .font(.system(size: 18, weight: .semibold))
                Text(label)
                    .font(.system(size: 11, weight: .medium))
                    .lineLimit(1)
            }
            .foregroundStyle(active ? Color(red: 0.48, green: 0.75, blue: 1.0) : .white.opacity(0.9))
            .frame(maxWidth: .infinity)
            .padding(.vertical, 10)
            .background(active ? Color.blue.opacity(0.24) : Color.white.opacity(0.09), in: RoundedRectangle(cornerRadius: 13, style: .continuous))
            .overlay(RoundedRectangle(cornerRadius: 13, style: .continuous).stroke(active ? Color.blue.opacity(0.75) : Color.white.opacity(0.12), lineWidth: 0.9))
        }
        .buttonStyle(.plain)
    }
}

/// Compact top card in iOS "远程协助" tab showing local device code + one-tap copy.
struct IOSLocalAssistDeviceCard: View {
    let localDeviceId: String
    let localShortId: String
    @State private var copied = false

    private var formattedId: String {
        let digits = localShortId.filter(\.isNumber)
        if digits.count == 9 {
            return "\(digits.prefix(3)) \(digits.dropFirst(3).prefix(3)) \(digits.suffix(3))"
        }
        return localShortId.isEmpty ? localDeviceId : localShortId
    }

    var body: some View {
        HStack(spacing: 12) {
            VStack(alignment: .leading, spacing: 4) {
                Text("本机设备码")
                    .font(.caption)
                    .foregroundStyle(.secondary)
                Text(formattedId)
                    .font(.system(size: 19, weight: .bold, design: .monospaced))
                    .foregroundStyle(.primary)
                    .lineLimit(1)
                    .minimumScaleFactor(0.65)
            }
            Spacer(minLength: 8)
            Button {
                UIPasteboard.general.string = formattedId.replacingOccurrences(of: " ", with: "")
                copied = true
                DispatchQueue.main.asyncAfter(deadline: .now() + 1.5) { copied = false }
            } label: {
                Text(copied ? "已复制" : "复制")
                    .font(.system(size: 13, weight: .semibold))
                    .foregroundStyle(copied ? .green : Color(red: 0.09, green: 0.47, blue: 1.0))
                    .padding(.horizontal, 12)
                    .padding(.vertical, 6)
                    .background(
                        (copied ? Color.green : Color(red: 0.09, green: 0.47, blue: 1.0)).opacity(0.10),
                        in: Capsule()
                    )
            }
            .buttonStyle(.plain)
        }
        .padding(.horizontal, 18)
        .padding(.vertical, 14)
        .background(Color.white, in: RoundedRectangle(cornerRadius: 20, style: .continuous))
        .shadow(color: Color.black.opacity(0.03), radius: 8, y: 2)
    }
}
