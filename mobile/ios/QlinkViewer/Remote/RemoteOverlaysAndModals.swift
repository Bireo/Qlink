import SwiftUI
import UIKit
import UniformTypeIdentifiers

/// Top-left stacked monospace telemetry HUD matching Image 6 (tap to toggle compact/full).
struct IOSRemoteNetworkHudView: View {
    @ObservedObject var bridge: QlinkBridge
    @ObservedObject var store: RemoteSessionStore
    @State private var compact = false

    var body: some View {
        let t = bridge.telemetry
        let activeDisp = bridge.displays.first(where: { $0.index == bridge.activeDisplayIndex })
        let encH = t.activeHeight > 0 ? t.activeHeight : (activeDisp?.height ?? 1080)
        let tierTag = store.customBitrateMode ? "自定义" : store.qualityPreset.label
        let resText = "\(String(encH))P · \(tierTag)"
        let relayWarn = t.isRelayOnly
        let targetFpsVal = Int(t.activeFps > 0 ? t.activeFps : UInt32(max(30, store.targetFps)))
        let isStaticIdle = t.fps > 0.5 && t.fps < 15.0 && t.kbps < 650.0 && t.lossPct < 1.5 && targetFpsVal >= 30

        Button {
            withAnimation(.easeOut(duration: 0.16)) { compact.toggle() }
        } label: {
            if compact {
                HStack(spacing: 5) {
                    Circle()
                        .fill(relayWarn ? RemotePalette.dangerRed : (t.rttMs < 60 ? RemotePalette.onlineGreen : RemotePalette.warningOrange))
                        .frame(width: 6, height: 6)
                    if relayWarn {
                        Text("纯中转")
                            .font(.system(size: 9.5, weight: .bold))
                            .foregroundStyle(Color(red: 1.0, green: 0.84, blue: 0.04))
                    }
                    Text(isStaticIdle ? "\(Int(t.rttMs))ms · 静止(\(String(targetFpsVal)))" : "\(Int(t.rttMs))ms · \(Int(t.fps))fps")
                        .font(.system(size: 10, weight: .medium, design: .monospaced))
                        .foregroundStyle(relayWarn ? Color(red: 1.0, green: 0.90, blue: 0.55) : Color.white.opacity(0.9))
                }
                .padding(.horizontal, 8)
                .padding(.vertical, 4)
                .background(relayWarn ? Color(red: 0.24, green: 0.11, blue: 0.04).opacity(0.86) : Color.black.opacity(0.68), in: Capsule())
                .overlay(
                    Capsule()
                        .strokeBorder(relayWarn ? Color(red: 1.0, green: 0.72, blue: 0.0).opacity(0.85) : Color.clear, lineWidth: 1.0)
                )
            } else {
                let kbpsStr = t.kbps >= 1000
                    ? String(format: "%.1f Mbps", t.kbps / 1000.0)
                    : String(format: "%.1f Kbps", t.kbps)
                let fpsLine = isStaticIdle
                    ? "\(Int(t.fps)) fps (静止·上限\(String(targetFpsVal)))"
                    : "\(Int(t.fps)) fps"
                let lines = [
                    store.formattedDuration(t.connectedSecs),
                    t.routeName,
                    fpsLine,
                    kbpsStr,
                    "\(Int(t.rttMs)) ms",
                    "\(Int(t.frameDelayMs)) ms frm.",
                    String(format: "%.1f%% loss", t.lossPct),
                    resText,
                ]
                VStack(alignment: .leading, spacing: 1.5) {
                    if relayWarn {
                        HStack(spacing: 4) {
                            Circle()
                                .fill(RemotePalette.dangerRed)
                                .frame(width: 5.5, height: 5.5)
                            Text("纯服务器中转")
                                .font(.system(size: 10, weight: .bold, design: .monospaced))
                                .foregroundStyle(Color(red: 1.0, green: 0.84, blue: 0.04))
                        }
                        .padding(.bottom, 1)
                    }
                    ForEach(lines, id: \.self) { line in
                        Text(line)
                            .font(.system(size: 10.5, weight: .regular, design: .monospaced))
                            .foregroundStyle(Color.white.opacity(0.82))
                    }
                }
                .padding(.horizontal, 7)
                .padding(.vertical, 5)
                .background(
                    relayWarn ? Color(red: 0.24, green: 0.11, blue: 0.04).opacity(0.82) : Color.black.opacity(0.46),
                    in: RoundedRectangle(cornerRadius: 7, style: .continuous)
                )
                .overlay(
                    RoundedRectangle(cornerRadius: 7, style: .continuous)
                        .strokeBorder(relayWarn ? Color(red: 1.0, green: 0.72, blue: 0.0).opacity(0.85) : Color.clear, lineWidth: 1.0)
                )
            }
        }
        .buttonStyle(.plain)
    }
}

/// Exact Image-3 Mobile Pure-Black 4-Item Bottom Action Bar: 展开所有窗口 / 显示桌面 / 键盘 / 操作.
struct IOSPortraitBottomActionBar: View {
    let drawerOpen: Bool
    let keyboardOpen: Bool
    let onExit: () -> Void
    let onExpandWindows: () -> Void
    let onShowDesktop: () -> Void
    let onToggleKeyboard: () -> Void
    let onToggleDrawer: () -> Void
    let onCollapse: () -> Void

    var body: some View {
        HStack(spacing: 0) {
            railItem(icon: "rectangle.3.group", label: "展开所有窗口", active: false, action: onExpandWindows)
            railItem(icon: "desktopcomputer", label: "显示桌面", active: false, action: onShowDesktop)
            railItem(icon: "keyboard", label: "键盘", active: keyboardOpen, action: onToggleKeyboard)
            railItem(icon: "switch.2", label: "操作", active: drawerOpen, action: onToggleDrawer)
        }
        .padding(.horizontal, 6)
        .padding(.top, 4)
        .padding(.bottom, 2)
        .frame(maxWidth: .infinity)
        .background(Color.black.ignoresSafeArea(edges: .bottom))
    }

    private func railItem(icon: String, label: String, active: Bool, action: @escaping () -> Void) -> some View {
        let tint: Color = active ? RemotePalette.primaryBlue : Color.white.opacity(0.86)
        return Button(action: action) {
            VStack(spacing: 2.5) {
                Image(systemName: icon)
                    .font(.system(size: 15.5, weight: .regular))
                    .foregroundStyle(tint)
                Text(label)
                    .font(.system(size: 9.5, weight: .regular))
                    .foregroundStyle(tint)
                    .lineLimit(1)
                    .minimumScaleFactor(0.85)
            }
            .frame(maxWidth: .infinity)
            .frame(height: 36)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
    }
}

/// Compact Landscape Right 44pt Vertical Standard Action Rail.
struct IOSLandscapeRightActionRail: View {
    let drawerOpen: Bool
    let keyboardOpen: Bool
    let onExit: () -> Void
    let onToggleDrawer: () -> Void
    let onToggleKeyboard: () -> Void
    let onShowDesktop: () -> Void
    let onExpandWindows: () -> Void
    let onCollapse: () -> Void

    var body: some View {
        VStack(spacing: 0) {
            railItem(icon: "switch.2", label: "操作", active: drawerOpen, action: onToggleDrawer)
            railItem(icon: "keyboard", label: "键盘", active: keyboardOpen, action: onToggleKeyboard)
            railItem(icon: "desktopcomputer", label: "桌面", active: false, action: onShowDesktop)
            railItem(icon: "rectangle.3.group", label: "窗口", active: false, action: onExpandWindows)
        }
        .padding(.vertical, 5)
        .frame(width: 44)
        .frame(maxHeight: .infinity)
        .background(Color.black.opacity(0.9), in: RoundedRectangle(cornerRadius: 11, style: .continuous))
    }

    private func railItem(icon: String, label: String, active: Bool, action: @escaping () -> Void) -> some View {
        let tint = active ? RemotePalette.primaryBlue : Color.white.opacity(0.86)
        return Button(action: action) {
            VStack(spacing: 2.5) {
                Image(systemName: icon).font(.system(size: 14.5, weight: .regular)).foregroundStyle(tint)
                Text(label)
                    .font(.system(size: 9.5, weight: .medium))
                    .foregroundStyle(tint)
                    .lineLimit(1)
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
    }
}

/// Pure Circular Floating Toolbar Button (Req 6):
/// - Circular dark translucent button (NO capsule, NO × close button!)
/// - Persisted position memory in UserDefaults (independent per orientation)
/// - Disambiguated gestures: Short tap opens toolbar immediately; Long-press (0.25s) unlocks drag-to-move!
struct IOSFloatingControlOrb: View {
    var canvasSize: CGSize = UIScreen.main.bounds.size
    var isLandscape: Bool = false
    var avoidKeyboardBottom: Bool = false
    let onExpandToolbar: () -> Void
    let onQuickExit: () -> Void

    @State private var posNorm: CGPoint = CGPoint(x: 0.92, y: 0.14)
    @State private var dragStartPos: CGPoint? = nil
    @State private var isDragArmed = false
    @State private var didDrag = false
    @State private var holdTask: Task<Void, Never>? = nil

    private var storageKeyX: String { isLandscape ? "qlink_orb_land_x_v2" : "qlink_orb_port_x_v2" }
    private var storageKeyY: String { isLandscape ? "qlink_orb_land_y_v2" : "qlink_orb_port_y_v2" }

    private func loadSavedPosition() {
        let ud = UserDefaults.standard
        if ud.object(forKey: storageKeyX) != nil && ud.object(forKey: storageKeyY) != nil {
            let x = CGFloat(ud.double(forKey: storageKeyX))
            let y = CGFloat(ud.double(forKey: storageKeyY))
            posNorm = CGPoint(x: min(0.95, max(0.05, x)), y: min(0.92, max(0.08, y)))
        } else {
            posNorm = isLandscape ? CGPoint(x: 0.93, y: 0.84) : CGPoint(x: 0.91, y: 0.14)
        }
    }

    private func savePosition(_ pt: CGPoint) {
        let ud = UserDefaults.standard
        ud.set(Double(pt.x), forKey: storageKeyX)
        ud.set(Double(pt.y), forKey: storageKeyY)
    }

    @State private var idleDimmed = false
    @State private var idleTask: Task<Void, Never>? = nil

    private func bumpIdleTimer() {
        idleDimmed = false
        idleTask?.cancel()
        idleTask = Task { @MainActor in
            try? await Task.sleep(nanoseconds: 3_000_000_000)
            guard !Task.isCancelled else { return }
            withAnimation(.easeOut(duration: 0.35)) { idleDimmed = true }
        }
    }

    var body: some View {
        let w = max(1, canvasSize.width)
        let h = max(1, canvasSize.height)
        let effectiveYNorm: CGFloat = avoidKeyboardBottom
            ? min(posNorm.y, isLandscape ? 0.20 : 0.26)
            : posNorm.y
        let px = min(w - 28, max(28, posNorm.x * w))
        let py = min(h - 32, max(32, effectiveYNorm * h))

        ZStack {
            Circle()
                .fill(isDragArmed ? Color(white: 0.24).opacity(0.92) : Color(white: 0.14).opacity(0.84))
                .overlay(
                    Circle().strokeBorder(
                        isDragArmed ? RemotePalette.primaryBlue.opacity(0.85) : Color.white.opacity(0.16),
                        lineWidth: isDragArmed ? 1.5 : 0.8
                    )
                )
                .frame(width: 38, height: 38)
            Image(systemName: "switch.2")
                .font(.system(size: 15.5, weight: .medium))
                .foregroundStyle(.white.opacity(0.92))
        }
        .frame(width: 44, height: 44)
        .contentShape(Circle())
        .opacity(isDragArmed ? 1.0 : (idleDimmed ? 0.45 : 0.94))
        .scaleEffect(isDragArmed ? 1.08 : 1.0)
        .shadow(color: .black.opacity(0.32), radius: 4, y: 1.5)
        .position(x: px, y: py)
        .animation(.spring(response: 0.30, dampingFraction: 0.82), value: avoidKeyboardBottom)
        .gesture(
            DragGesture(minimumDistance: 0, coordinateSpace: .local)
                .onChanged { val in
                    bumpIdleTimer()
                    if dragStartPos == nil {
                        dragStartPos = CGPoint(x: px, y: py)
                        didDrag = false
                        isDragArmed = false
                    }
                    let dist = hypot(val.translation.width, val.translation.height)
                    if dist > 8 {
                        if !isDragArmed {
                            isDragArmed = true
                            UIImpactFeedbackGenerator(style: .light).impactOccurred()
                        }
                        didDrag = true
                        let start = dragStartPos ?? CGPoint(x: px, y: py)
                        let nx = min(w - 28, max(28, start.x + val.translation.width)) / w
                        let ny = min(h - 32, max(32, start.y + val.translation.height)) / h
                        posNorm = CGPoint(x: nx, y: ny)
                    }
                }
                .onEnded { val in
                    let dist = hypot(val.translation.width, val.translation.height)
                    if didDrag || isDragArmed {
                        let start = dragStartPos ?? CGPoint(x: px, y: py)
                        let predX = start.x + val.predictedEndTranslation.width
                        let snapX = (predX < w * 0.5) ? (28 / w) : ((w - 28) / w)
                        let snapped = CGPoint(x: snapX, y: posNorm.y)
                        withAnimation(.spring(response: 0.30, dampingFraction: 0.78)) {
                            posNorm = snapped
                        }
                        savePosition(snapped)
                    } else if dist <= 10 {
                        onExpandToolbar()
                    }
                    dragStartPos = nil
                    isDragArmed = false
                    didDrag = false
                    bumpIdleTimer()
                }
        )
        .onAppear {
            loadSavedPosition()
            bumpIdleTimer()
        }
        .onDisappear { idleTask?.cancel() }
        .onChange(of: isLandscape) { _ in loadSavedPosition() }
    }
}

/// Fixed Mouse Buttons + Draggable Visual Scroll Slider matching Image 6 red boxes (Req 6):
/// - Lower-right: Middle click circular button + visible draggable scroll thumb track (NO arrow buttons!)
/// - Bottom-center: Left click circular button + Right click circular button
struct IOSFloatingMouseOrbsView: View {
    var isLandscape: Bool = false
    let onButton: (_ button: UInt32, _ pressed: Bool) -> Void
    var onScroll: (_ dy: Int32) -> Void = { _ in }

    @State private var leftDown = false
    @State private var midDown = false
    @State private var rightDown = false
    @State private var wheelThumbOffset: CGFloat = 0
    @State private var lastWheelEmitY: CGFloat = 0
    @State private var edgeScrollTask: Task<Void, Never>? = nil
    @State private var edgeScrollDir: Int32 = 0

    private func stopEdgeScroll() {
        edgeScrollTask?.cancel()
        edgeScrollTask = nil
        edgeScrollDir = 0
    }

    private func updateEdgeScroll(dir: Int32) {
        if dir == 0 {
            stopEdgeScroll()
            return
        }
        guard dir != edgeScrollDir else { return }
        stopEdgeScroll()
        edgeScrollDir = dir
        edgeScrollTask = Task { @MainActor in
            try? await Task.sleep(nanoseconds: 140_000_000)
            while !Task.isCancelled {
                onScroll(dir * 90)
                try? await Task.sleep(nanoseconds: 65_000_000)
            }
        }
    }

    private func releaseAllIfHeld() {
        stopEdgeScroll()
        if leftDown { leftDown = false; onButton(1, false) }
        if midDown { midDown = false; onButton(3, false) }
        if rightDown { rightDown = false; onButton(2, false) }
    }

    var body: some View {
        GeometryReader { geo in
            ZStack {
                // Lower-right group: Compact Middle button + Slim draggable scroll slider (inset safely from right edge)
                HStack(spacing: 10) {
                    mouseCircleButton(zone: .middle, btn: 3, size: 40, pressed: $midDown)
                    scrollSliderTrack
                }
                .position(
                    x: geo.size.width - max(66, geo.safeAreaInsets.trailing + 48),
                    y: isLandscape ? geo.size.height * 0.56 : geo.size.height * 0.68
                )

                // Bottom-center group: Compact Left button + Right button
                HStack(spacing: 42) {
                    mouseCircleButton(zone: .left, btn: 1, size: 40, pressed: $leftDown)
                    mouseCircleButton(zone: .right, btn: 2, size: 40, pressed: $rightDown)
                }
                .position(
                    x: isLandscape ? geo.size.width * 0.62 : geo.size.width * 0.48,
                    y: isLandscape ? geo.size.height - max(48, geo.safeAreaInsets.bottom + 30) : geo.size.height * 0.84
                )
            }
        }
        .onDisappear { releaseAllIfHeld() }
    }

    private var scrollSliderTrack: some View {
        let trackH: CGFloat = 104
        let thumbH: CGFloat = 36
        let maxTravel = (trackH - thumbH) * 0.5 - 3

        return ZStack {
            RoundedRectangle(cornerRadius: 8, style: .continuous)
                .fill(Color(white: 0.14).opacity(0.80))
                .overlay(
                    RoundedRectangle(cornerRadius: 8, style: .continuous)
                        .strokeBorder(Color.white.opacity(0.12), lineWidth: 0.7)
                )
                .frame(width: 28, height: trackH)

            // Visible movable thumb pill with subtle grip indicators
            VStack(spacing: 4) {
                Image(systemName: "arrowtriangle.up.fill")
                    .font(.system(size: 5.5))
                    .foregroundStyle(RemotePalette.primaryBlue)
                Circle()
                    .fill(RemotePalette.primaryBlue)
                    .frame(width: 4, height: 4)
                Image(systemName: "arrowtriangle.down.fill")
                    .font(.system(size: 5.5))
                    .foregroundStyle(RemotePalette.primaryBlue)
            }
            .frame(width: 22, height: thumbH)
            .background(Color(white: 0.86), in: RoundedRectangle(cornerRadius: 6, style: .continuous))
            .offset(y: wheelThumbOffset)
        }
        .contentShape(Rectangle())
        .gesture(
            DragGesture(minimumDistance: 0)
                .onChanged { val in
                    let clamped = min(maxTravel, max(-maxTravel, val.translation.height))
                    wheelThumbOffset = clamped
                    let step: CGFloat = 8.0
                    let delta = val.translation.height - lastWheelEmitY
                    if abs(delta) >= step {
                        let ticks = Int32(delta / step)
                        onScroll(-ticks * 90)
                        lastWheelEmitY += CGFloat(ticks) * step
                    }
                    if clamped >= maxTravel - 3 {
                        updateEdgeScroll(dir: -1)
                    } else if clamped <= -maxTravel + 3 {
                        updateEdgeScroll(dir: 1)
                    } else {
                        updateEdgeScroll(dir: 0)
                    }
                }
                .onEnded { _ in
                    stopEdgeScroll()
                    lastWheelEmitY = 0
                    withAnimation(.spring(response: 0.24, dampingFraction: 0.72)) {
                        wheelThumbOffset = 0
                    }
                }
        )
    }

    private func mouseCircleButton(zone: UuMouseButtonIcon.Zone, btn: UInt32, size: CGFloat, pressed: Binding<Bool>) -> some View {
        ZStack {
            Circle()
                .fill(pressed.wrappedValue ? Color(white: 0.28).opacity(0.88) : Color(white: 0.14).opacity(0.76))
                .overlay(
                    Circle().strokeBorder(
                        pressed.wrappedValue ? RemotePalette.primaryBlue.opacity(0.75) : Color.white.opacity(0.12),
                        lineWidth: 0.9
                    )
                )
            UuMouseButtonIcon(zone: zone, size: size * 0.52)
        }
        .frame(width: max(44, size), height: max(44, size))
        .scaleEffect(pressed.wrappedValue ? 0.96 : 1.0)
        .contentShape(Circle())
        .gesture(
            DragGesture(minimumDistance: 0)
                .onChanged { _ in
                    if !pressed.wrappedValue {
                        UIImpactFeedbackGenerator(style: .light).impactOccurred()
                        pressed.wrappedValue = true
                        onButton(btn, true)
                    }
                }
                .onEnded { _ in
                    if pressed.wrappedValue {
                        pressed.wrappedValue = false
                        DispatchQueue.main.asyncAfter(deadline: .now() + 0.012) {
                            onButton(btn, false)
                        }
                    }
                }
        )
    }
}

/// 3-Step Interactive Onboarding Guide Overlay (Flat Standard UI).
struct IOSOnboardingGuideOverlay: View {
    @Binding var step: Int
    let onDismiss: () -> Void

    var body: some View {
        ZStack {
            Color.black.opacity(0.82).ignoresSafeArea()

            if step == 0 {
                VStack(spacing: 18) {
                    Text("鼠标模式手势操作").font(.system(size: 17, weight: .bold)).foregroundStyle(.white)
                    HStack(spacing: 22) {
                        gestureBadge("hand.draw", "单指移动/双击拖拽")
                        gestureBadge("hand.tap", "长按/双指点按右键")
                        gestureBadge("arrow.up.and.down", "双指平滑滚轮")
                    }
                    Button { withAnimation { step = 1 } } label: {
                        Text("下一步 (1/3)")
                            .font(.system(size: 13, weight: .semibold))
                            .foregroundStyle(.white)
                            .padding(.horizontal, 20)
                            .padding(.vertical, 8)
                            .background(RemotePalette.primaryBlue, in: Capsule())
                    }
                    .buttonStyle(.plain)
                }
            } else if step == 1 {
                VStack {
                    HStack(spacing: 2) {
                        hotZone(Color.orange.opacity(0.82), "返回与隐藏", "底栏一键隐藏为小悬浮钮或退出")
                        hotZone(Color.green.opacity(0.76), "三模键盘", "支持单次粘滞 Ctrl/Shift 与符号直出")
                        hotZone(RemotePalette.primaryBlue.opacity(0.84), "指针速度调节", "操作面板内可自由调节指针灵敏度")
                    }
                    .frame(height: 82)
                    Spacer()
                    HStack(spacing: 10) {
                        Button { withAnimation { step = 0 } } label: {
                            Image(systemName: "chevron.left").foregroundStyle(.white)
                                .frame(width: 34, height: 34)
                                .background(RemotePalette.cardSurfaceAlt, in: Circle())
                        }
                        Button { withAnimation { step = 2 } } label: {
                            Text("下一步 (2/3)").font(.system(size: 13, weight: .semibold)).foregroundStyle(.white)
                                .padding(.horizontal, 20).padding(.vertical, 8)
                                .background(RemotePalette.primaryBlue, in: Capsule())
                        }
                    }
                    .padding(.bottom, 28)
                }
            } else {
                VStack(spacing: 14) {
                    Image(systemName: "gamecontroller.fill")
                        .font(.system(size: 32))
                        .foregroundStyle(RemotePalette.primaryBlue)
                    Text("控制中心开启按键映射").font(.system(size: 17, weight: .bold)).foregroundStyle(.white)
                    Text("内置办公效率轮盘与 FPS/ARPG 3D 视角方案，支持自由拖拽自定义按键、组合键与滚轮。")
                        .font(.system(size: 12.5))
                        .foregroundStyle(RemotePalette.textSecondary)
                        .multilineTextAlignment(.center)
                        .padding(.horizontal, 32)
                    HStack(spacing: 10) {
                        Button { withAnimation { step = 1 } } label: {
                            Image(systemName: "chevron.left").foregroundStyle(.white)
                                .frame(width: 34, height: 34)
                                .background(RemotePalette.cardSurfaceAlt, in: Circle())
                        }
                        Button(action: onDismiss) {
                            Text("知道了 (3/3)").font(.system(size: 13, weight: .semibold)).foregroundStyle(.white)
                                .padding(.horizontal, 20).padding(.vertical, 8)
                                .background(RemotePalette.primaryBlue, in: Capsule())
                        }
                    }
                }
            }
        }
    }

    private func gestureBadge(_ icon: String, _ label: String) -> some View {
        VStack(spacing: 8) {
            Image(systemName: icon)
                .font(.system(size: 20, weight: .medium))
                .foregroundStyle(.white)
                .frame(width: 48, height: 48)
                .background(RemotePalette.cardSurface, in: Circle())
            Text(label).font(.system(size: 11.5, weight: .medium)).foregroundStyle(.white)
        }
    }

    private func hotZone(_ color: Color, _ title: String, _ desc: String) -> some View {
        VStack(spacing: 3) {
            Text(title).font(.system(size: 12, weight: .bold)).foregroundStyle(.white)
            Text(desc).font(.system(size: 10)).foregroundStyle(Color.white.opacity(0.92)).multilineTextAlignment(.center)
        }
        .padding(6)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .background(color)
    }
}

/// Full-Screen Standard File Transfer Sheet (with DRIVES root & Parent Directory navigation).
struct IOSLightFileTransferSheet: View {
    let deviceName: String
    let hubWsUrl: String
    let targetId: String
    let forceRelay: Bool
    @ObservedObject var bridge: QlinkBridge
    let onDismiss: () -> Void

    @State private var showBrowser = false
    @State private var remotePath = ""
    @State private var entries: [RemoteDirEntry] = []
    @State private var loading = false
    @State private var statusBanner: String? = nil
    @State private var loadError: String? = nil
    @State private var showDocPicker = false
    @State private var shareFileUrl: URL? = nil

    @State private var inProgress: [String] = []
    @State private var received: [(label: String, url: URL)] = []
    @State private var sent: [String] = []
    @State private var expandedGroup = 0

    private var downloadsDir: URL {
        let docs = FileManager.default.urls(for: .documentDirectory, in: .userDomainMask).first
            ?? FileManager.default.temporaryDirectory
        let dir = docs.appendingPathComponent("QlinkDownloads", isDirectory: true)
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        return dir
    }

    private func loadDir(_ path: String) {
        loading = true
        statusBanner = nil
        loadError = nil
        Task {
            do {
                let listing = try await bridge.listRemoteDir(hubUrl: hubWsUrl, targetId: targetId, remotePath: path, forceRelay: forceRelay)
                remotePath = listing.path
                entries = listing.entries.sorted { a, b in
                    if a.is_dir != b.is_dir { return a.is_dir }
                    return a.name.localizedCaseInsensitiveCompare(b.name) == .orderedAscending
                }
            } catch {
                loadError = error.localizedDescription
                statusBanner = "目录读取失败：\(error.localizedDescription)"
            }
            loading = false
        }
    }

    private func navigateUp() {
        let trimmed = remotePath.trimmingCharacters(in: CharacterSet(charactersIn: "\\/"))
        if trimmed.isEmpty || trimmed == "DRIVES" || trimmed == "此电脑" {
            loadDir("DRIVES")
            return
        }
        if trimmed.count <= 3 && trimmed.contains(":") {
            loadDir("DRIVES")
            return
        }
        if let range = trimmed.range(of: "\\", options: .backwards) ?? trimmed.range(of: "/", options: .backwards) {
            let parent = String(trimmed[..<range.lowerBound])
            loadDir(parent.count == 2 && parent.hasSuffix(":") ? "\(parent)\\" : parent)
        } else {
            loadDir("DRIVES")
        }
    }

    private func joinRemote(base: String, name: String) -> String {
        if base.isEmpty || base == "DRIVES" || base == "此电脑" { return name }
        let sep = base.hasSuffix("\\") || base.hasSuffix("/") ? "" : "\\"
        return "\(base)\(sep)\(name)"
    }

    var body: some View {
        VStack(spacing: 0) {
            ZStack {
                HStack {
                    Button {
                        if showBrowser { showBrowser = false } else { onDismiss() }
                    } label: {
                        Image(systemName: showBrowser ? "chevron.left" : "xmark")
                            .font(.system(size: 14, weight: .semibold))
                            .foregroundStyle(RemotePalette.lightTextPrimary)
                            .frame(width: 34, height: 34)
                            .background(Color.white, in: Circle())
                    }
                    .buttonStyle(.plain)
                    Spacer()
                }
                Text(showBrowser ? "浏览电脑文件" : deviceName)
                    .font(.system(size: 16, weight: .bold))
                    .foregroundStyle(RemotePalette.lightTextPrimary)
            }
            .padding(.horizontal, 14)
            .padding(.vertical, 10)

            if let prog = bridge.activeFileTransfer, prog.state == "running" {
                VStack(alignment: .leading, spacing: 6) {
                    HStack(spacing: 8) {
                        ProgressView().scaleEffect(0.75)
                        Text("\(prog.direction == "upload" ? "上传中" : "下载中") · \(prog.name)")
                            .font(.system(size: 12.5, weight: .semibold))
                            .foregroundStyle(RemotePalette.lightTextPrimary)
                            .lineLimit(1)
                        Spacer()
                        Button {
                            bridge.pauseFileTransfer()
                        } label: {
                            Text("暂停")
                                .font(.system(size: 11, weight: .semibold))
                                .foregroundStyle(.white)
                                .padding(.horizontal, 10)
                                .padding(.vertical, 4)
                                .background(Color.orange, in: Capsule())
                        }
                        .buttonStyle(.plain)
                    }
                    ProgressView(value: prog.fraction)
                        .tint(RemotePalette.primaryBlue)
                    HStack {
                        let pct = Int((prog.fraction * 100.0).rounded())
                        Text("\(pct)% · \(RemoteSessionStore.formatTrafficBytes(prog.doneBytes)) / \(prog.totalBytes > 0 ? RemoteSessionStore.formatTrafficBytes(prog.totalBytes) : "...")")
                            .font(.system(size: 11).monospacedDigit())
                            .foregroundStyle(RemotePalette.lightTextSecondary)
                        Spacer()
                        if prog.speedBps > 0 {
                            Text("\(RemoteSessionStore.formatTrafficBytes(prog.speedBps))/s")
                                .font(.system(size: 11, weight: .semibold).monospacedDigit())
                                .foregroundStyle(RemotePalette.primaryBlue)
                        }
                    }
                }
                .padding(.horizontal, 12)
                .padding(.vertical, 9)
                .background(Color.white, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                .padding(.horizontal, 14)
                .padding(.bottom, 6)
            }

            if !showBrowser {
                HStack(spacing: 20) {
                    bigCircleAction(icon: "photo.on.rectangle.angled", color: .orange, label: "发送照片/视频") { showDocPicker = true }
                    bigCircleAction(icon: "folder.fill", color: RemotePalette.primaryBlue, label: "发送文件") { showDocPicker = true }
                    bigCircleAction(icon: "desktopcomputer.and.arrow.down", color: .purple, label: "浏览电脑文件") {
                        showBrowser = true
                        loadDir(remotePath.isEmpty ? "DRIVES" : remotePath)
                    }
                }
                .padding(.vertical, 16)

                if let statusBanner {
                    Text(statusBanner)
                        .font(.system(size: 12))
                        .foregroundStyle(RemotePalette.primaryBlue)
                        .padding(.bottom, 8)
                }

                ScrollView {
                    VStack(spacing: 0) {
                        accordionRow("传输中 (\(inProgress.count))", items: inProgress, idx: 1)
                        Divider()
                        receivedAccordionRow
                        Divider()
                        accordionRow("已发送 (\(sent.count))", items: sent, idx: 3)
                        Divider()
                        Text("PC 端默认接收路径：当前用户 Downloads\\Qlink\niPhone 接收路径：文件 App → Qlink → QlinkDownloads\n所有传输经 QUIC E2EE + BLAKE3 断点续传校验。")
                            .font(.system(size: 11))
                            .foregroundStyle(RemotePalette.lightTextSecondary)
                            .multilineTextAlignment(.center)
                            .padding(.top, 28)
                            .padding(.horizontal, 20)
                    }
                }
                .background(Color.white)
            } else {
                ScrollView(.horizontal, showsIndicators: false) {
                    HStack(spacing: 8) {
                        Button("上一级") { navigateUp() }
                            .font(.system(size: 12, weight: .semibold))
                            .foregroundStyle(RemotePalette.primaryBlue)
                            .padding(.horizontal, 10)
                            .padding(.vertical, 5)
                            .background(Color.white, in: Capsule())
                        ForEach([("桌面", "DESKTOP"), ("下载", "DOWNLOADS"), ("文档", "DOCUMENTS"), ("磁盘", "DRIVES")], id: \.1) { title, key in
                            Button(title) { loadDir(key) }
                                .font(.system(size: 12, weight: .medium))
                                .foregroundStyle(RemotePalette.lightTextPrimary)
                                .padding(.horizontal, 10)
                                .padding(.vertical, 5)
                                .background(Color.white, in: Capsule())
                        }
                    }
                    .padding(.horizontal, 14)
                }
                .padding(.bottom, 6)

                HStack(spacing: 6) {
                    Text(remotePath.isEmpty ? "此电脑" : remotePath)
                        .font(.system(size: 11.5))
                        .foregroundStyle(RemotePalette.lightTextSecondary)
                        .lineLimit(1)
                        .truncationMode(.middle)
                    Spacer()
                    Button {
                        loadDir(remotePath.isEmpty ? "DESKTOP" : remotePath)
                    } label: {
                        Image(systemName: "arrow.clockwise")
                            .font(.system(size: 12, weight: .semibold))
                            .foregroundStyle(RemotePalette.primaryBlue)
                    }
                    .buttonStyle(.plain)
                }
                .padding(.horizontal, 14)
                .padding(.bottom, 8)

                if loading {
                    Spacer()
                    ProgressView("正在读取电脑目录...")
                    Spacer()
                } else if let err = loadError, entries.isEmpty {
                    Spacer()
                    VStack(spacing: 10) {
                        Image(systemName: "exclamationmark.triangle.fill")
                            .font(.system(size: 28))
                            .foregroundStyle(RemotePalette.warningOrange)
                        Text(err)
                            .font(.system(size: 12.5))
                            .foregroundStyle(RemotePalette.lightTextSecondary)
                            .multilineTextAlignment(.center)
                            .padding(.horizontal, 24)
                        Button("重试") {
                            loadDir(remotePath.isEmpty ? "DESKTOP" : remotePath)
                        }
                        .font(.system(size: 13, weight: .semibold))
                        .foregroundStyle(.white)
                        .padding(.horizontal, 20)
                        .padding(.vertical, 8)
                        .background(RemotePalette.primaryBlue, in: Capsule())
                    }
                    Spacer()
                } else {
                    List(entries) { entry in
                        Button {
                            let next = joinRemote(base: remotePath, name: entry.name)
                            if entry.is_dir {
                                loadDir(next)
                            } else {
                                inProgress.append("下载中：\(entry.name)")
                                let safeName = (entry.name as NSString).lastPathComponent
                                let cleanName = safeName.isEmpty ? "download.bin" : safeName
                                let dst = downloadsDir.appendingPathComponent(cleanName)
                                let partDst = downloadsDir.appendingPathComponent(".\(cleanName).qlinkpart")
                                Task {
                                    do {
                                        let bytes = try await bridge.downloadRemoteFile(hubUrl: hubWsUrl, targetId: targetId, remotePath: next, localPath: partDst.path, forceRelay: forceRelay)
                                        inProgress.removeAll { $0 == "下载中：\(entry.name)" }
                                        if bytes == -2 {
                                            statusBanner = "已暂停下载：\(entry.name)（再次点击自动断点续传）"
                                        } else {
                                            try? FileManager.default.removeItem(at: dst)
                                            try FileManager.default.moveItem(at: partDst, to: dst)
                                            bridge.activeFileTransfer = nil
                                            received.insert(("\(entry.name) (\(RemoteSessionStore.formatTrafficBytes(UInt64(max(0, bytes)))))", dst), at: 0)
                                            statusBanner = "已保存至本地下载：\(entry.name)"
                                            expandedGroup = 2
                                            showBrowser = false
                                            shareFileUrl = dst
                                        }
                                    } catch {
                                        inProgress.removeAll { $0 == "下载中：\(entry.name)" }
                                        statusBanner = "下载失败（已保留断点）：\(error.localizedDescription)"
                                    }
                                }
                            }
                        } label: {
                            HStack(spacing: 10) {
                                Image(systemName: entry.is_dir ? "folder.fill" : "doc.fill")
                                    .foregroundStyle(entry.is_dir ? RemotePalette.primaryBlue : RemotePalette.lightTextSecondary)
                                VStack(alignment: .leading, spacing: 2) {
                                    Text(entry.name)
                                        .font(.system(size: 14, weight: .medium))
                                        .foregroundStyle(RemotePalette.lightTextPrimary)
                                        .lineLimit(1)
                                    if !entry.is_dir {
                                        Text(RemoteSessionStore.formatTrafficBytes(entry.size))
                                            .font(.system(size: 11))
                                            .foregroundStyle(RemotePalette.lightTextSecondary)
                                    }
                                }
                                Spacer()
                                if !entry.is_dir {
                                    Image(systemName: "arrow.down.circle").foregroundStyle(RemotePalette.primaryBlue)
                                } else {
                                    Image(systemName: "chevron.right").font(.system(size: 11)).foregroundStyle(Color.gray.opacity(0.6))
                                }
                            }
                        }
                    }
                    .listStyle(.plain)
                }
            }
        }
        .background(RemotePalette.lightBg.ignoresSafeArea())
        .sheet(item: Binding(
            get: { shareFileUrl.map { LightShareURL(url: $0) } },
            set: { if $0 == nil { shareFileUrl = nil } }
        )) { item in
            LightShareSheet(items: [item.url])
        }
        .fileImporter(isPresented: $showDocPicker, allowedContentTypes: [.item]) { res in
            guard case .success(let url) = res else { return }
            let access = url.startAccessingSecurityScopedResource()
            defer { if access { url.stopAccessingSecurityScopedResource() } }
            let name = url.lastPathComponent
            let tmp = FileManager.default.temporaryDirectory.appendingPathComponent(name)
            try? FileManager.default.removeItem(at: tmp)
            try? FileManager.default.copyItem(at: url, to: tmp)
            let canPutInCurrent = !remotePath.isEmpty && remotePath != "DRIVES" && remotePath != "此电脑"
            let remoteDest = canPutInCurrent ? joinRemote(base: remotePath, name: name) : name
            inProgress.append("上传中：\(name)")
            Task {
                do {
                    let bytes = try await bridge.uploadLocalFile(hubUrl: hubWsUrl, targetId: targetId, localPath: tmp.path, remotePath: remoteDest, forceRelay: forceRelay)
                    inProgress.removeAll { $0 == "上传中：\(name)" }
                    sent.insert("\(name) (\(max(1, bytes / 1024)) KB)", at: 0)
                    statusBanner = "上传成功：\(name)"
                } catch {
                    inProgress.removeAll { $0 == "上传中：\(name)" }
                    statusBanner = "上传失败：\(error.localizedDescription)"
                }
            }
        }
    }

    private func bigCircleAction(icon: String, color: Color, label: String, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            VStack(spacing: 6) {
                Image(systemName: icon)
                    .font(.system(size: 22, weight: .medium))
                    .foregroundStyle(color)
                    .frame(width: 54, height: 54)
                    .background(Color.white, in: Circle())
                    .overlay(Circle().strokeBorder(Color.black.opacity(0.06), lineWidth: 0.7))
                Text(label)
                    .font(.system(size: 11))
                    .foregroundStyle(RemotePalette.lightTextPrimary)
                    .multilineTextAlignment(.center)
                    .frame(width: 92)
            }
        }
        .buttonStyle(.plain)
    }

    private var receivedAccordionRow: some View {
        VStack(alignment: .leading, spacing: 0) {
            Button {
                withAnimation { expandedGroup = (expandedGroup == 2) ? 0 : 2 }
            } label: {
                HStack {
                    Text("已接收 (\(received.count))").font(.system(size: 13.5, weight: .medium)).foregroundStyle(RemotePalette.lightTextPrimary)
                    Spacer()
                    Image(systemName: expandedGroup == 2 ? "chevron.up" : "chevron.down")
                        .font(.system(size: 11.5))
                        .foregroundStyle(RemotePalette.lightTextSecondary)
                }
                .padding(.horizontal, 18)
                .padding(.vertical, 14)
            }
            .buttonStyle(.plain)

            if expandedGroup == 2 && !received.isEmpty {
                VStack(alignment: .leading, spacing: 6) {
                    ForEach(Array(received.enumerated()), id: \.offset) { _, item in
                        Button {
                            shareFileUrl = item.url
                        } label: {
                            HStack {
                                Text(item.label).font(.system(size: 12)).foregroundStyle(RemotePalette.lightTextPrimary)
                                Spacer()
                                Text("打开/分享")
                                    .font(.system(size: 11, weight: .semibold))
                                    .foregroundStyle(RemotePalette.primaryBlue)
                            }
                        }
                        .buttonStyle(.plain)
                    }
                }
                .padding(.horizontal, 18)
                .padding(.vertical, 8)
                .frame(maxWidth: .infinity, alignment: .leading)
                .background(RemotePalette.lightBg)
            }
        }
    }

    private func accordionRow(_ title: String, items: [String], idx: Int) -> some View {
        VStack(alignment: .leading, spacing: 0) {
            Button {
                withAnimation { expandedGroup = (expandedGroup == idx) ? 0 : idx }
            } label: {
                HStack {
                    Text(title).font(.system(size: 13.5, weight: .medium)).foregroundStyle(RemotePalette.lightTextPrimary)
                    Spacer()
                    Image(systemName: expandedGroup == idx ? "chevron.up" : "chevron.down")
                        .font(.system(size: 11.5))
                        .foregroundStyle(RemotePalette.lightTextSecondary)
                }
                .padding(.horizontal, 18)
                .padding(.vertical, 14)
            }
            .buttonStyle(.plain)

            if expandedGroup == idx && !items.isEmpty {
                VStack(alignment: .leading, spacing: 4) {
                    ForEach(items, id: \.self) { it in
                        Text(it).font(.system(size: 12)).foregroundStyle(RemotePalette.lightTextSecondary)
                    }
                }
                .padding(.horizontal, 18)
                .padding(.vertical, 8)
                .frame(maxWidth: .infinity, alignment: .leading)
                .background(RemotePalette.lightBg)
            }
        }
    }
}

private struct LightShareURL: Identifiable {
    let url: URL
    var id: String { url.path }
}

private struct LightShareSheet: UIViewControllerRepresentable {
    let items: [Any]
    func makeUIViewController(context: Context) -> UIActivityViewController {
        UIActivityViewController(activityItems: items, applicationActivities: nil)
    }
    func updateUIViewController(_ uiViewController: UIActivityViewController, context: Context) {}
}

/// Real Persistent ConPTY Remote Terminal Sheet (Flat Standard UI)
struct IOSRemoteTerminalSheet: View {
    let hubWsUrl: String
    let targetId: String
    let forceRelay: Bool
    @ObservedObject var bridge: QlinkBridge
    let onDismiss: () -> Void

    @State private var cmdDraft = ""

    var body: some View {
        VStack(spacing: 0) {
            RemoteDrawerHeaderView(
                title: bridge.ptyConnected ? "远程终端 (已连接)" : (bridge.ptyError != nil ? "远程终端 (连接失败)" : "远程终端 (连接中...)"),
                onBack: {
                    bridge.closePty()
                    onDismiss()
                }
            )

            if let err = bridge.ptyError {
                HStack(spacing: 8) {
                    Text(err)
                        .font(.system(size: 11.5))
                        .foregroundStyle(Color(red: 1.0, green: 0.48, blue: 0.46))
                        .lineLimit(2)
                    Spacer()
                    Button("重试连接") {
                        Task {
                            _ = await bridge.openPty(hubUrl: hubWsUrl, targetId: targetId, sessionId: "ios-main", cols: 90, rows: 28, forceRelay: forceRelay)
                        }
                    }
                    .font(.system(size: 11.5, weight: .semibold))
                    .foregroundStyle(.white)
                    .padding(.horizontal, 10)
                    .padding(.vertical, 5)
                    .background(RemotePalette.primaryBlue, in: Capsule())
                }
                .padding(.horizontal, 12)
                .padding(.vertical, 8)
                .background(Color(red: 0.22, green: 0.08, blue: 0.09))
            }

            ScrollViewReader { proxy in
                ScrollView {
                    Text(bridge.ptyOutput.isEmpty ? "正在连接 Windows ConPTY 持久化终端..." : bridge.ptyOutput)
                        .font(.system(size: 11.5, design: .monospaced))
                        .foregroundStyle(Color(red: 0.90, green: 0.93, blue: 0.96))
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .padding(10)
                        .id("bottom")
                }
                .onChange(of: bridge.ptyOutput.count) { _ in
                    proxy.scrollTo("bottom", anchor: .bottom)
                }
            }

            HStack(spacing: 6) {
                ForEach([("Ctrl+C", "\u{03}"), ("Tab", "\t"), ("Esc", "\u{1B}"), ("Clear", "cls\r\n")], id: \.0) { lbl, seq in
                    Button(lbl) { bridge.writePty(seq) }
                        .font(.system(size: 11, weight: .medium))
                        .foregroundStyle(.white)
                        .padding(.horizontal, 9)
                        .padding(.vertical, 5)
                        .background(RemotePalette.cardSurfaceAlt, in: Capsule())
                }
                Spacer()
            }
            .padding(.horizontal, 10)
            .padding(.vertical, 5)

            HStack(spacing: 8) {
                TextField("输入 PowerShell / CMD 命令...", text: $cmdDraft)
                    .foregroundStyle(.white)
                    .font(.system(size: 13, design: .monospaced))
                    .padding(.horizontal, 10)
                    .padding(.vertical, 9)
                    .background(RemotePalette.cardSurface, in: RoundedRectangle(cornerRadius: 8))
                    .submitLabel(.send)
                    .onSubmit { sendCmd() }

                Button("执行") { sendCmd() }
                    .font(.system(size: 13, weight: .semibold))
                    .foregroundStyle(.white)
                    .padding(.horizontal, 14)
                    .padding(.vertical, 9)
                    .background(RemotePalette.primaryBlue, in: RoundedRectangle(cornerRadius: 8))
            }
            .padding(10)
        }
        .background(Color(red: 0.05, green: 0.067, blue: 0.09).ignoresSafeArea())
        .task {
            if !bridge.ptyConnected {
                _ = await bridge.openPty(hubUrl: hubWsUrl, targetId: targetId, sessionId: "ios-main", cols: 90, rows: 28, forceRelay: forceRelay)
            }
        }
    }

    private func sendCmd() {
        let line = cmdDraft + "\r\n"
        cmdDraft = ""
        bridge.writePty(line)
    }
}

/// Real QUIC Port Forward Sheet (Flat Standard UI)
struct IOSPortForwardSheet: View {
    let hubWsUrl: String
    let targetId: String
    let forceRelay: Bool
    @ObservedObject var bridge: QlinkBridge
    let onDismiss: () -> Void

    @State private var localPortStr = "18080"
    @State private var remoteHost = "127.0.0.1"
    @State private var remotePortStr = "8080"
    @State private var feedback: String? = nil

    var body: some View {
        VStack(spacing: 0) {
            RemoteDrawerHeaderView(title: "端口映射 / 内网穿透", onBack: onDismiss)
            ScrollView {
                VStack(spacing: 12) {
                    VStack(alignment: .leading, spacing: 8) {
                        Text("新增加密端口隧道").font(.system(size: 13.5, weight: .semibold)).foregroundStyle(.white)
                        HStack(spacing: 8) {
                            TextField("手机本地端口", text: $localPortStr).keyboardType(.numberPad)
                                .foregroundStyle(.white).padding(9).background(RemotePalette.segmentTrack, in: RoundedRectangle(cornerRadius: 8))
                            TextField("电脑目标端口", text: $remotePortStr).keyboardType(.numberPad)
                                .foregroundStyle(.white).padding(9).background(RemotePalette.segmentTrack, in: RoundedRectangle(cornerRadius: 8))
                        }
                        TextField("目标主机 (默认 127.0.0.1)", text: $remoteHost)
                            .foregroundStyle(.white).padding(9).background(RemotePalette.segmentTrack, in: RoundedRectangle(cornerRadius: 8))
                        Button {
                            let lp = UInt16(localPortStr) ?? 0
                            guard let rp = UInt16(remotePortStr), rp > 0 else {
                                feedback = "请输入有效目标端口 (1-65535)"
                                return
                            }
                            Task {
                                do {
                                    let entry = try await bridge.startPortForward(hubUrl: hubWsUrl, targetId: targetId, localPort: lp, remoteHost: remoteHost, remotePort: rp, forceRelay: forceRelay)
                                    feedback = "隧道已建立：\(entry.summary)"
                                } catch {
                                    feedback = "启动失败：\(error.localizedDescription)"
                                }
                            }
                        } label: {
                            Text("启动映射隧道")
                                .font(.system(size: 13, weight: .semibold))
                                .foregroundStyle(.white)
                                .frame(maxWidth: .infinity)
                                .padding(.vertical, 9)
                                .background(RemotePalette.primaryBlue, in: RoundedRectangle(cornerRadius: 8))
                        }
                        .buttonStyle(.plain)
                        if let feedback {
                            Text(feedback).font(.system(size: 11.5)).foregroundStyle(RemotePalette.primaryBlue)
                        }
                    }
                    .padding(12)
                    .remoteCard()

                    RemoteSectionHeader(title: "运行中的隧道 (\(bridge.portForwards.count))")
                    VStack(spacing: 0) {
                        if bridge.portForwards.isEmpty {
                            Text("暂无活跃端口映射").font(.system(size: 12.5)).foregroundStyle(RemotePalette.textSecondary)
                                .frame(maxWidth: .infinity).padding(14)
                        } else {
                            ForEach(bridge.portForwards) { pf in
                                HStack {
                                    VStack(alignment: .leading, spacing: 2) {
                                        Text(pf.summary).font(.system(size: 13, weight: .medium)).foregroundStyle(.white)
                                        Text("本机访问 http://127.0.0.1:\(pf.localPort)").font(.system(size: 11)).foregroundStyle(RemotePalette.textSecondary)
                                    }
                                    Spacer()
                                    Button("停止") { bridge.stopPortForward(localPort: pf.localPort) }
                                        .font(.system(size: 12.5, weight: .semibold))
                                        .foregroundStyle(RemotePalette.dangerRed)
                                }
                                .padding(12)
                                RemoteRowDividerView()
                            }
                        }
                    }
                    .remoteCard()
                }
                .padding(12)
            }
        }
        .background(RemotePalette.drawerBg.ignoresSafeArea())
    }
}

/// Standard "更多工具" Sheet (Reorderable + WoL/Reboot/Shutdown, Zero Liquid Glass).
struct IOSLightMoreToolsSheet: View {
    let online: Bool
    @Binding var toolOrder: [String]
    let onAction: (String) -> Void
    let onDismiss: () -> Void

    @State private var reordering = false

    private let meta: [String: (String, String)] = [
        "files": ("文件传输", "folder.badge.gearshape"),
        "viewOnly": ("观看模式", "play.rectangle"),
        "terminal": ("终端", "terminal"),
        "wol": ("远程开机", "power.circle"),
        "reboot": ("重启", "arrow.clockwise"),
        "shutdown": ("关机", "power"),
    ]

    var body: some View {
        VStack(spacing: 0) {
            ZStack {
                HStack {
                    Button(action: onDismiss) {
                        Image(systemName: "chevron.left")
                            .font(.system(size: 15, weight: .semibold))
                            .foregroundStyle(RemotePalette.lightTextPrimary)
                            .frame(width: 34, height: 34)
                            .background(Color.white, in: Circle())
                    }
                    .buttonStyle(.plain)
                    Spacer()
                    Button {
                        withAnimation { reordering.toggle() }
                    } label: {
                        Text(reordering ? "完成" : "调整顺序")
                            .font(.system(size: 12, weight: .semibold))
                            .foregroundStyle(RemotePalette.primaryBlue)
                            .padding(.horizontal, 11)
                            .padding(.vertical, 6)
                            .background(Color.white, in: Capsule())
                    }
                    .buttonStyle(.plain)
                }
                Text("更多工具")
                    .font(.system(size: 16, weight: .bold))
                    .foregroundStyle(RemotePalette.lightTextPrimary)
            }
            .padding(.horizontal, 14)
            .padding(.vertical, 10)

            ScrollView {
                VStack(spacing: 10) {
                    VStack(spacing: 0) {
                        ForEach(Array(toolOrder.prefix(3).enumerated()), id: \.element) { idx, key in
                            toolRow(key: key, idx: idx, enabled: true)
                            if idx < 2 { Divider().padding(.horizontal, 14) }
                        }
                    }
                    .background(Color.white, in: RoundedRectangle(cornerRadius: 12))

                    VStack(spacing: 0) {
                        ForEach(Array(toolOrder.dropFirst(3).enumerated()), id: \.element) { offset, key in
                            let idx = offset + 3
                            let enabled = (key == "wol") ? !online : online
                            toolRow(key: key, idx: idx, enabled: enabled)
                            if offset < toolOrder.dropFirst(3).count - 1 { Divider().padding(.horizontal, 14) }
                        }
                    }
                    .background(Color.white, in: RoundedRectangle(cornerRadius: 12))
                }
                .padding(14)
            }
        }
        .background(RemotePalette.lightBg.ignoresSafeArea())
    }

    private func toolRow(key: String, idx: Int, enabled: Bool) -> some View {
        let info = meta[key] ?? (key, "square.grid.2x2")
        let fg = enabled ? RemotePalette.lightTextPrimary : Color.gray.opacity(0.55)
        return Button {
            guard enabled && !reordering else { return }
            onAction(key)
        } label: {
            HStack(spacing: 11) {
                Image(systemName: info.1).font(.system(size: 16)).foregroundStyle(fg).frame(width: 22)
                Text(info.0).font(.system(size: 14, weight: .medium)).foregroundStyle(fg)
                Spacer()
                if reordering && idx > 0 {
                    Button {
                        withAnimation {
                            let item = toolOrder.remove(at: idx)
                            toolOrder.insert(item, at: idx - 1)
                        }
                    } label: {
                        Image(systemName: "arrow.up.circle.fill").foregroundStyle(RemotePalette.primaryBlue)
                    }
                } else {
                    Image(systemName: "chevron.right").font(.system(size: 11.5)).foregroundStyle(Color.gray.opacity(0.6))
                }
            }
            .padding(.horizontal, 16)
            .padding(.vertical, 14)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
    }
}
