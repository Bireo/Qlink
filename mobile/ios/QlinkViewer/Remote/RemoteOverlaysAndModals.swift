import SwiftUI
import UIKit
import UniformTypeIdentifiers

struct IOSRemoteLinkSignal: View {
    @ObservedObject var bridge: QlinkBridge
    @ObservedObject var telemetryStore: QlinkTelemetryStore
    var showLatency = false

    var body: some View {
        TimelineView(.periodic(from: .now, by: 1)) { _ in
            let sample = telemetryStore.telemetry
            let age = Date().timeIntervalSince(bridge.lastTelemetryAt)
            let fresh = bridge.isConnected && age >= 0 && age < 3
                && sample.rttMs.isFinite && sample.rttMs > 0 && sample.rttMs < 3_600_000
            let label = fresh ? String(format: "网络延时 %.0f ms", sample.rttMs) : "网络延时 —"
            HStack(spacing: 8) {
                NetworkSignalBarsView(connected: fresh, rttMs: sample.rttMs, lossPct: sample.lossPct)
                if showLatency {
                    Text(label).font(.system(size: 15.5, weight: .bold)).foregroundStyle(.white)
                }
            }
            .accessibilityElement(children: .ignore)
            .accessibilityLabel(Text(label))
        }
    }
}

/// Top-left stacked monospace telemetry HUD matching Image 6 (tap to toggle compact/full).
struct IOSRemoteNetworkHudView: View {
    @ObservedObject var bridge: QlinkBridge
    @ObservedObject private var telemetryStore: QlinkTelemetryStore
    @ObservedObject var store: RemoteSessionStore
    @State private var compact = false
    @State private var localSessionAnchor: Date? = nil

    init(bridge: QlinkBridge, store: RemoteSessionStore) {
        self.bridge = bridge
        self._telemetryStore = ObservedObject(wrappedValue: bridge.telemetryStore)
        self.store = store
    }

    private func syncLocalSessionAnchor() {
        if bridge.isConnected && bridge.hasFirstVideoFrame {
            if localSessionAnchor == nil {
                localSessionAnchor = Date()
            }
        } else {
            localSessionAnchor = nil
        }
    }

    var body: some View {
        TimelineView(.periodic(from: .now, by: 1.0)) { context in
            let now = context.date
            let t = telemetryStore.telemetry
            let tierTag = store.customBitrateMode ? "自定义" : store.qualityPreset.label
            let srBadge = store.activeSuperResTierLabel(bridge: bridge).map { " · 超分\($0)" } ?? ""
            let relayWarn = t.isRelayOnly
            let hwMaxFps = max(60, min(144, Int(UIScreen.main.maximumFramesPerSecond)))
            let expectedMaxFps = min(max(30, store.targetFps), hwMaxFps)
            // Suppress steady-FPS badge during 2.5s FPS/Super-Res transition window and never falsely
            // flag normal 120Hz hardware alignment when user selected 144fps on a 120Hz ProMotion screen.
            let inFpsTransition = store.superResPendingAction != nil
                || now.timeIntervalSince(store.lastFpsSwitchAt) < 2.5
            let frameAge = bridge.lastSubmittedFrameAt.map { max(0, now.timeIntervalSince($0)) } ?? .infinity
            let anchorDate = store.sessionFirstFrameAt ?? localSessionAnchor
            let sessionAge: TimeInterval = anchorDate.map { max(0, now.timeIntervalSince($0)) } ?? 0
            // Prevent false orange "● 恢复中" flash on brand-new connections before first telemetry arrives.
            let hasFreshTelemetry = bridge.lastTelemetryAt != .distantPast
                && (anchorDate.map { bridge.lastTelemetryAt >= $0.addingTimeInterval(-1.5) } ?? true)
            let telemetryAge: TimeInterval = hasFreshTelemetry ? max(0, now.timeIntervalSince(bridge.lastTelemetryAt)) : 0
            let metricsCurrent = bridge.isConnected && hasFreshTelemetry && telemetryAge < 2.5
            // Nil = no current presentation sample, distinct from a real measured zero.
            let validRendererFps: Float? = t.renderedFps.flatMap { value in
                value.isFinite && value >= 0 && value <= 1000 ? value : nil
            }
            let shownFps = metricsCurrent ? validRendererFps : nil
            let fpsValue = shownFps.map { String(Int($0.rounded())) } ?? "—"
            // Only the actual stream height, never this viewer's panel or a fabricated 1080P.
            let encH = metricsCurrent ? t.activeHeight : 0
            let heightTag = encH > 0 ? "\(encH)P" : "—P"
            let resText = "\(heightTag) · \(tierTag)\(srBadge)"
            let delayEstimate = t.displayFrameDelayMs
            let delayKnown = metricsCurrent && delayEstimate.isFinite && delayEstimate > 0
            let rttKnown = metricsCurrent && t.rttMs.isFinite && t.rttMs > 0 && t.rttMs < 3_600_000
            let rttValue = rttKnown ? String(Int(t.rttMs)) : "—"
            let inConnectGrace = bridge.isConnected && (anchorDate == nil || sessionAge < 3.5)
            let isDeadSocket = bridge.hasFirstVideoFrame
                && !inConnectGrace
                && (hasFreshTelemetry ? telemetryAge >= 2.5 : sessionAge >= 4.0)
            // A live, low-traffic link with few actual presentations and no lost frames
            // can be static; a configured FPS target or missing presentation sample is not proof.
            let isCleanStatic = bridge.isConnected
                && !isDeadSocket
                && hasFreshTelemetry
                && telemetryAge < 2.5
                && shownFps.map { $0 < 0.5 } == true
                && t.kbps < 650.0
                && t.lossPct < 1.5
                && t.fecUnrecFrames == 0
                && frameAge >= 1.5
            let isStalledRecovering = bridge.hasFirstVideoFrame
                && (!bridge.isConnected
                    || isDeadSocket
                    || (!inConnectGrace && frameAge >= 1.5 && !isCleanStatic)
                    || (!inConnectGrace && shownFps.map { $0 < 1.0 } == true && (t.fecUnrecFrames > 0 || t.lossPct >= 1.0)))
            let steadyFpsActive = !inFpsTransition
                && !isStalledRecovering
                && shownFps.map { abs($0 - Float(t.activeFps)) <= 2.0 } == true
                && t.activeFps >= 15
                && Int(t.activeFps) + 2 < expectedMaxFps
            let isStaticIdle = !isStalledRecovering && !inConnectGrace && isCleanStatic
            let localElapsedSecs: UInt64 = (bridge.isConnected && bridge.hasFirstVideoFrame && anchorDate != nil)
                ? UInt64(max(0, Int(sessionAge)))
                : 0
            let effectiveConnectedSecs = max(t.connectedSecs, localElapsedSecs)
            let isPad = QlinkOrientationManager.isPad

            Button {
                withAnimation(.easeOut(duration: 0.16)) { compact.toggle() }
            } label: {
                if compact {
                    HStack(spacing: 5) {
                        Circle()
                            .fill(
                                relayWarn
                                    ? RemotePalette.dangerRed
                                    : (isStalledRecovering
                                        ? RemotePalette.warningOrange
                                        : (rttKnown && t.rttMs < 60 ? RemotePalette.onlineGreen : RemotePalette.warningOrange))
                            )
                            .frame(width: 6, height: 6)
                        if relayWarn {
                            Text("纯中转")
                                .font(.system(size: 9.5, weight: .bold))
                                .foregroundStyle(Color(red: 1.0, green: 0.84, blue: 0.04))
                                .allowsHitTesting(false)
                        }
                        if store.precisionPointerMode {
                            Text("指针")
                                .font(.system(size: 9.5, weight: .semibold))
                                .foregroundStyle(Color(red: 0.45, green: 0.78, blue: 1.0))
                                .padding(.horizontal, 5)
                                .padding(.vertical, 1.5)
                                .background(Color(red: 0.08, green: 0.52, blue: 1.0).opacity(0.24), in: Capsule())
                                .allowsHitTesting(false)
                        }
                        if steadyFpsActive {
                            Text("稳帧\(t.activeFps)")
                                .font(.system(size: 9.5, weight: .medium, design: .monospaced))
                                .foregroundStyle(Color(red: 0.62, green: 0.90, blue: 0.72))
                                .allowsHitTesting(false)
                        }
                        Text(isStalledRecovering
                            ? "-- ms · 恢复中"
                            : (isStaticIdle ? "\(rttValue)ms · \(fpsValue)fps (可能静止)" : "\(rttValue)ms · \(fpsValue)fps"))
                            .font(.system(size: 10, weight: .medium, design: .monospaced))
                            .monospacedDigit()
                            .foregroundStyle(
                                relayWarn
                                    ? Color(red: 1.0, green: 0.90, blue: 0.55)
                                    : (isStalledRecovering ? RemotePalette.warningOrange : Color.white.opacity(0.9))
                            )
                    }
                    .padding(.horizontal, 8)
                    .padding(.vertical, 4)
                    .background(relayWarn ? Color(red: 0.24, green: 0.11, blue: 0.04).opacity(0.86) : Color.black.opacity(0.68), in: Capsule())
                    .overlay(
                        Capsule()
                            .strokeBorder(
                                relayWarn
                                    ? Color(red: 1.0, green: 0.72, blue: 0.0).opacity(0.85)
                                    : (isStalledRecovering ? RemotePalette.warningOrange.opacity(0.55) : Color.white.opacity(0.14)),
                                lineWidth: relayWarn ? 1.0 : 0.5
                            )
                    )
                } else {
                    let kbpsStr = (isStalledRecovering || !metricsCurrent)
                        ? "-- Kbps"
                        : (t.kbps >= 1000
                            ? String(format: "%.1f Mbps", t.kbps / 1000.0)
                            : String(format: "%.1f Kbps", t.kbps))
                    let fpsLine: String = {
                        if isStalledRecovering {
                            return "\(fpsValue) fps (恢复中)"
                        } else if steadyFpsActive {
                            return "\(fpsValue) fps (稳帧\(t.activeFps))"
                        } else if isStaticIdle {
                            return "\(fpsValue) fps (可能静止)"
                        } else {
                            return "\(fpsValue) fps"
                        }
                    }()
                    let lines: [String] = {
                        var arr = [
                            store.formattedDuration(effectiveConnectedSecs),
                            t.routeName,
                            fpsLine,
                            kbpsStr,
                            isStalledRecovering ? "-- ms" : "\(rttValue) ms",
                            (isStalledRecovering || !delayKnown) ? "-- ms frm." : String(format: "≈%.1f ms frm.", delayEstimate),
                            (isStalledRecovering || !metricsCurrent) ? "-- loss" : String(format: "%.1f%% loss", t.lossPct),
                            resText,
                        ]
                        if !isStalledRecovering && metricsCurrent && t.segmentedSumMs > 0.1 {
                            if t.decP50Ms >= 0.05 {
                                arr.append(
                                    String(
                                        format: "c%.0f·e%.0f·n%.0f·s%.0f·p%.0fms",
                                        t.capP50Ms, t.encP50Ms, t.netFecP50Ms, t.decP50Ms, t.presentP50Ms
                                    )
                                )
                            } else {
                                arr.append(
                                    String(
                                        format: "c%.0f·e%.0f·n%.0f·p%.0fms",
                                        t.capP50Ms, t.encP50Ms, t.netFecP50Ms, t.presentP50Ms
                                    )
                                )
                            }
                        }
                        return arr
                    }()
                    VStack(alignment: .leading, spacing: isPad ? 1.5 : 1.0) {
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
                            .allowsHitTesting(false)
                        } else if isStalledRecovering {
                            HStack(spacing: 4) {
                                Circle()
                                    .fill(RemotePalette.warningOrange)
                                    .frame(width: 5.5, height: 5.5)
                                Text("恢复中")
                                    .font(.system(size: 10, weight: .bold, design: .monospaced))
                                    .foregroundStyle(RemotePalette.warningOrange)
                            }
                            .padding(.bottom, 1)
                            .allowsHitTesting(false)
                        }
                        if store.precisionPointerMode {
                            Text("指针")
                                .font(.system(size: 9.5, weight: .semibold))
                                .foregroundStyle(Color(red: 0.45, green: 0.78, blue: 1.0))
                                .padding(.horizontal, 5)
                                .padding(.vertical, 1)
                                .background(Color(red: 0.08, green: 0.52, blue: 1.0).opacity(0.24), in: Capsule())
                                .padding(.bottom, 1)
                                .allowsHitTesting(false)
                        }
                        // Stable positional identity (`id: \.offset`) prevents SwiftUI from running
                        // insert/remove slide animations on text changes during external `withAnimation` calls!
                        ForEach(Array(lines.enumerated()), id: \.offset) { _, line in
                            Text(line)
                                .font(.system(size: isPad ? 10.5 : 9.5, weight: .regular, design: .monospaced))
                                .monospacedDigit()
                                .lineLimit(1)
                                .foregroundStyle(Color.white.opacity(0.86))
                        }
                    }
                    .fixedSize(horizontal: true, vertical: true)
                    .padding(.horizontal, isPad ? 10 : 6.5)
                    .padding(.vertical, isPad ? 7 : 4.5)
                    .background(
                        relayWarn ? Color(red: 0.24, green: 0.11, blue: 0.04).opacity(0.84) : Color.black.opacity(isPad ? 0.62 : 0.68),
                        in: RoundedRectangle(cornerRadius: isPad ? 11 : 7, style: .continuous)
                    )
                    .overlay(
                        RoundedRectangle(cornerRadius: isPad ? 11 : 7, style: .continuous)
                            .strokeBorder(
                                relayWarn
                                    ? Color(red: 1.0, green: 0.72, blue: 0.0).opacity(0.85)
                                    : (isStalledRecovering ? RemotePalette.warningOrange.opacity(0.55) : Color.white.opacity(0.14)),
                                lineWidth: relayWarn ? 1.0 : 0.5
                            )
                    )
                }
            }
            .buttonStyle(.plain)
            // Isolate telemetry HUD from external drawer `withAnimation` transactions (e.g. tapping
            // FPS segmented bar) so the top-left HUD NEVER jitters, shifts, or bounces!
            .transaction { tx in
                tx.animation = nil
            }
        }
        .onAppear { syncLocalSessionAnchor() }
        .onChange(of: bridge.isConnected) { _ in syncLocalSessionAnchor() }
        .onChange(of: bridge.hasFirstVideoFrame) { _ in syncLocalSessionAnchor() }
    }
}

/// Exact Image-3 Mobile Pure-Black 4-Item Bottom Action Bar: 展开所有窗口 / 显示桌面 / 键盘 / 操作.
struct IOSPortraitBottomActionBar: View {
    let drawerOpen: Bool
    let keyboardOpen: Bool
    var safeBottom: CGFloat = 0
    let onExit: () -> Void
    let onExpandWindows: () -> Void
    let onShowDesktop: () -> Void
    let onToggleKeyboard: () -> Void
    let onToggleDrawer: () -> Void

    var body: some View {
        let isPad = QlinkOrientationManager.isPad
        HStack(spacing: 0) {
            railItem(icon: "rectangle.3.group", label: "展开所有窗口", active: false, isPad: isPad, action: onExpandWindows)
            railItem(icon: "desktopcomputer", label: "显示桌面", active: false, isPad: isPad, action: onShowDesktop)
            railItem(icon: "keyboard", label: "键盘", active: keyboardOpen, isPad: isPad, action: onToggleKeyboard)
            railItem(icon: "switch.2", label: "操作", active: drawerOpen, isPad: isPad, action: onToggleDrawer)
        }
        .frame(maxWidth: isPad ? 520 : .infinity)
        .padding(.horizontal, isPad ? 16 : 6)
        .padding(.top, isPad ? 6 : 4)
        .padding(.bottom, max(isPad ? 4 : 2, safeBottom))
        .frame(maxWidth: .infinity)
        .background(Color.black.ignoresSafeArea(edges: .bottom))
        .ignoresSafeArea(.keyboard)
    }

    private func railItem(icon: String, label: String, active: Bool, isPad: Bool, action: @escaping () -> Void) -> some View {
        let tint: Color = active ? RemotePalette.primaryBlue : Color.white.opacity(0.86)
        return Button(action: action) {
            VStack(spacing: isPad ? 3.5 : 2.5) {
                Image(systemName: icon)
                    .font(.system(size: isPad ? 17.5 : 15.5, weight: .regular))
                    .foregroundStyle(tint)
                Text(label)
                    .font(.system(size: isPad ? 11 : 9.5, weight: .regular))
                    .foregroundStyle(tint)
                    .lineLimit(1)
                    .minimumScaleFactor(0.85)
            }
            .frame(maxWidth: .infinity)
            .frame(height: isPad ? 42 : 36)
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

    var body: some View {
        let isPad = QlinkOrientationManager.isPad
        VStack(spacing: 0) {
            railItem(icon: "switch.2", label: "操作", active: drawerOpen, isPad: isPad, action: onToggleDrawer)
            railItem(icon: "keyboard", label: "键盘", active: keyboardOpen, isPad: isPad, action: onToggleKeyboard)
            railItem(icon: "desktopcomputer", label: "桌面", active: false, isPad: isPad, action: onShowDesktop)
            railItem(icon: "rectangle.3.group", label: "窗口", active: false, isPad: isPad, action: onExpandWindows)
        }
        .padding(.vertical, isPad ? 10 : 5)
        .frame(width: isPad ? 54 : 44)
        .frame(maxHeight: isPad ? 360 : .infinity)
        .background(Color.black.opacity(0.9), in: RoundedRectangle(cornerRadius: isPad ? 16 : 11, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: isPad ? 16 : 11, style: .continuous)
                .strokeBorder(Color.white.opacity(isPad ? 0.12 : 0.0), lineWidth: 0.6)
        )
        .ignoresSafeArea(.keyboard)
    }

    private func railItem(icon: String, label: String, active: Bool, isPad: Bool, action: @escaping () -> Void) -> some View {
        let tint = active ? RemotePalette.primaryBlue : Color.white.opacity(0.86)
        return Button(action: action) {
            VStack(spacing: isPad ? 4 : 2.5) {
                Image(systemName: icon).font(.system(size: isPad ? 17 : 14.5, weight: .regular)).foregroundStyle(tint)
                Text(label)
                    .font(.system(size: isPad ? 10.5 : 9.5, weight: .medium))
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
/// - Disambiguated gestures: Short tap opens toolbar immediately; Long-press (0.28s) unlocks drag-to-move!
struct IOSFloatingControlOrb: View {
    var canvasSize: CGSize = UIScreen.main.bounds.size
    var safeInsets: EdgeInsets = EdgeInsets()
    var isLandscape: Bool = false
    var avoidKeyboardBottom: Bool = false
    let onExpandToolbar: () -> Void

    @State private var posNorm: CGPoint = CGPoint(x: 0.92, y: 0.14)
    @State private var kbTempPosNorm: CGPoint? = nil
    @GestureState private var gestureActive = false
    @State private var isTouching = false
    @State private var isDragArmed = false
    @State private var dragOffset: CGSize = .zero
    @State private var maxMovePt: CGFloat = 0
    @State private var armTask: Task<Void, Never>? = nil

    private var storageKeyX: String { isLandscape ? "qlink_orb_land_x_v2" : "qlink_orb_port_x_v2" }
    private var storageKeyY: String { isLandscape ? "qlink_orb_land_y_v2" : "qlink_orb_port_y_v2" }

    private func loadSavedPosition() {
        let ud = UserDefaults.standard
        if ud.object(forKey: storageKeyX) != nil && ud.object(forKey: storageKeyY) != nil {
            let x = CGFloat(ud.double(forKey: storageKeyX))
            let y = CGFloat(ud.double(forKey: storageKeyY))
            posNorm = CGPoint(
                x: x.isFinite ? min(1, max(0, x)) : 0.91,
                y: y.isFinite ? min(1, max(0, y)) : 0.14
            )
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
        let minX = min(safeInsets.leading + 28, max(0, w - 28))
        let maxX = max(minX, w - safeInsets.trailing - 28)
        let minY = min(safeInsets.top + 30, max(0, h - 30))
        let maxY = max(minY, h - safeInsets.bottom - 30)
        let displayedNorm: CGPoint = {
            if avoidKeyboardBottom {
                if let temp = kbTempPosNorm { return temp }
                return CGPoint(x: posNorm.x, y: min(posNorm.y, isLandscape ? 0.20 : 0.26))
            }
            return posNorm
        }()
        let px = min(maxX, max(minX, displayedNorm.x * w))
        let py = min(maxY, max(minY, displayedNorm.y * h))

        let isPad = QlinkOrientationManager.isPad
        let visualD: CGFloat = isPad ? 46 : 38
        let hitD: CGFloat = isPad ? 52 : 44
        ZStack {
            Circle()
                .fill(isDragArmed ? Color(white: 0.24).opacity(0.92) : Color(white: 0.14).opacity(0.84))
                .overlay(
                    Circle().strokeBorder(
                        isDragArmed ? RemotePalette.primaryBlue.opacity(0.85) : Color.white.opacity(0.16),
                        lineWidth: isDragArmed ? 1.5 : 0.8
                    )
                )
                .frame(width: visualD, height: visualD)
            Image(systemName: "switch.2")
                .font(.system(size: isPad ? 18 : 15.5, weight: .medium))
                .foregroundStyle(.white.opacity(0.92))
        }
        .frame(width: hitD, height: hitD)
        .contentShape(Circle())
        .opacity(isDragArmed ? 1.0 : (idleDimmed ? 0.45 : 0.94))
        .scaleEffect(isDragArmed ? 1.10 : 1.0)
        .shadow(color: isDragArmed ? RemotePalette.primaryBlue.opacity(0.36) : .black.opacity(0.32), radius: isDragArmed ? 7 : 4, y: 1.5)
        .animation(.spring(response: 0.22, dampingFraction: 0.78), value: isDragArmed)
        .gesture(
            DragGesture(minimumDistance: 0, coordinateSpace: .global)
                .updating($gestureActive) { _, state, _ in
                    state = true
                }
                .onChanged { val in
                    if !isTouching {
                        isTouching = true
                        isDragArmed = false
                        maxMovePt = 0
                        dragOffset = .zero
                        bumpIdleTimer()
                        armTask?.cancel()
                        armTask = Task { @MainActor in
                            try? await Task.sleep(nanoseconds: 280_000_000)
                            guard !Task.isCancelled, isTouching, !isDragArmed, maxMovePt <= 12.0 else { return }
                            isDragArmed = true
                            bumpIdleTimer()
                            UIImpactFeedbackGenerator(style: .light).impactOccurred()
                        }
                    }

                    let dist = hypot(val.translation.width, val.translation.height)
                    if dist > maxMovePt { maxMovePt = dist }

                    if isDragArmed {
                        dragOffset = val.translation
                    } else if maxMovePt > 12.0 {
                        armTask?.cancel()
                        armTask = nil
                    }
                }
                .onEnded { val in
                    armTask?.cancel()
                    armTask = nil
                    let wasArmed = isDragArmed
                    let moved = maxMovePt
                    let finalOffset = wasArmed ? val.translation : .zero
                    isTouching = false
                    isDragArmed = false
                    dragOffset = .zero
                    maxMovePt = 0
                    bumpIdleTimer()

                    if wasArmed {
                        let endX = px + finalOffset.width
                        let endY = min(maxY, max(minY, py + finalOffset.height))
                        let snappedX = (endX < (minX + maxX) * 0.5 ? minX : maxX) / w
                        let snapped = CGPoint(x: snappedX, y: endY / h)
                        if avoidKeyboardBottom {
                            withAnimation(.spring(response: 0.30, dampingFraction: 0.78)) {
                                kbTempPosNorm = snapped
                            }
                        } else {
                            withAnimation(.spring(response: 0.30, dampingFraction: 0.78)) {
                                posNorm = snapped
                            }
                            savePosition(snapped)
                        }
                    } else if moved <= 14.0 {
                        UIImpactFeedbackGenerator(style: .light).impactOccurred()
                        onExpandToolbar()
                    }
                }
        )
        .onChange(of: gestureActive) { active in
            // System-cancelled gesture fallback: `.onEnded` never runs on iOS system interruption
            if !active && isTouching {
                armTask?.cancel()
                armTask = nil
                isTouching = false
                isDragArmed = false
                dragOffset = .zero
                maxMovePt = 0
            }
        }
        .onChange(of: avoidKeyboardBottom) { avoiding in
            if !avoiding {
                kbTempPosNorm = nil
            }
        }
        .accessibilityLabel("展开工具栏")
        .accessibilityAddTraits(.isButton)
        .accessibilityAction { onExpandToolbar() }
        .position(x: min(maxX, max(minX, px + dragOffset.width)),
                  y: min(maxY, max(minY, py + dragOffset.height)))
        .animation(.spring(response: 0.30, dampingFraction: 0.82), value: avoidKeyboardBottom)
        .onAppear {
            loadSavedPosition()
            bumpIdleTimer()
        }
        .onDisappear {
            armTask?.cancel()
            armTask = nil
            idleTask?.cancel()
            isTouching = false
            isDragArmed = false
            dragOffset = .zero
            maxMovePt = 0
        }
        .onChange(of: isLandscape) { _ in
            armTask?.cancel()
            isTouching = false
            isDragArmed = false
            dragOffset = .zero
            kbTempPosNorm = nil
            loadSavedPosition()
        }
        .ignoresSafeArea(.keyboard)
    }
}

/// Floating Mouse Controls (Left, Right, Middle, Scroll Track):
/// - Supports configurable opacity (15%..100%)
/// - Zero-conflict smart reposition: stationary single-finger long-press (>=0.45s, <14pt, no 2nd canvas finger) lifts & drags freely (including Left button), persisted per orientation
/// - Short tap (<0.42s) = click; 2nd finger active on canvas = immediate 0ms mouse_down drag-select
/// - Scroll track vertical drag >=14pt = smooth scroll + haptic detents; stationary 0.42s = reposition
struct IOSFloatingMouseOrbsView: View {
    @ObservedObject var store: RemoteSessionStore
    var isLandscape: Bool = false
    var safeInsets: EdgeInsets = EdgeInsets()
    var rightReserve: CGFloat = 0
    var bottomReserve: CGFloat = 0
    var mappedControls: Set<UInt32> = []
    let onButton: (_ button: UInt32, _ pressed: Bool) -> Void
    var onScroll: (_ dy: Int32) -> Void = { _ in }

    var body: some View {
        let opacity = max(0.15, min(1.0, store.mouseButtonsOpacity))
        let _ = store.mouseControlPosVersion
        let isPad = QlinkOrientationManager.isPad
        let orbBtnSize: CGFloat = isPad ? 48 : 40
        GeometryReader { geo in
            let effectiveSafe = (safeInsets == EdgeInsets()) ? geo.safeAreaInsets : safeInsets
            ZStack {
                if !mappedControls.contains(3) {
                    IOSFloatingMouseOrbButton(
                        controlId: .middle,
                        zone: .middle,
                        btn: 3,
                        size: orbBtnSize,
                        opacity: opacity,
                        store: store,
                        isLandscape: isLandscape,
                        isPad: isPad,
                        stageSize: geo.size,
                        safeInsets: effectiveSafe,
                        rightReserve: rightReserve,
                        bottomReserve: bottomReserve,
                        onButton: onButton
                    )
                }

                if !mappedControls.contains(0) {
                    IOSFloatingMouseScrollTrack(
                        opacity: opacity,
                        store: store,
                        isLandscape: isLandscape,
                        isPad: isPad,
                        stageSize: geo.size,
                        safeInsets: effectiveSafe,
                        rightReserve: rightReserve,
                        bottomReserve: bottomReserve,
                        onScroll: onScroll
                    )
                }

                if !mappedControls.contains(1) {
                    IOSFloatingMouseOrbButton(
                        controlId: .left,
                        zone: .left,
                        btn: 1,
                        size: orbBtnSize,
                        opacity: opacity,
                        store: store,
                        isLandscape: isLandscape,
                        isPad: isPad,
                        stageSize: geo.size,
                        safeInsets: effectiveSafe,
                        rightReserve: rightReserve,
                        bottomReserve: bottomReserve,
                        onButton: onButton
                    )
                }

                if !mappedControls.contains(2) {
                    IOSFloatingMouseOrbButton(
                        controlId: .right,
                        zone: .right,
                        btn: 2,
                        size: orbBtnSize,
                        opacity: opacity,
                        store: store,
                        isLandscape: isLandscape,
                        isPad: isPad,
                        stageSize: geo.size,
                        safeInsets: effectiveSafe,
                        rightReserve: rightReserve,
                        bottomReserve: bottomReserve,
                        onButton: onButton
                    )
                }
            }
        }
        .coordinateSpace(name: "mouseOrbsStage")
        .ignoresSafeArea(.keyboard)
    }
}

private struct IOSFloatingMouseOrbButton: View {
    let controlId: IOSMouseControlId
    let zone: UuMouseButtonIcon.Zone
    let btn: UInt32
    let size: CGFloat
    let opacity: Double
    @ObservedObject var store: RemoteSessionStore
    let isLandscape: Bool
    let isPad: Bool
    let stageSize: CGSize
    let safeInsets: EdgeInsets
    let rightReserve: CGFloat
    let bottomReserve: CGFloat
    let onButton: (_ button: UInt32, _ pressed: Bool) -> Void

    @GestureState private var gestureActive = false
    @State private var isTouching = false
    @State private var buttonSentDown = false
    @State private var repositionMode = false
    @State private var maxMovePt: CGFloat = 0
    @State private var startCenter: CGPoint = .zero
    @State private var dragCenter: CGPoint = .zero
    @State private var repositionTask: Task<Void, Never>? = nil

    private var clampedRestingCenter: CGPoint {
        let norm = store.mouseControlPosition(for: controlId, isLandscape: isLandscape, isPad: isPad)
        let defaultPos = store.defaultMouseControlPosition(for: controlId, isLandscape: isLandscape, isPad: isPad)
        let rawY: CGFloat
        if !isLandscape && abs(norm.x - defaultPos.x) < 0.001 && abs(norm.y - defaultPos.y) < 0.001 {
            // Keep default portrait orbs stably anchored inside the bottom black-bar safe zone below the desktop.
            let stableReserve = max(bottomReserve, isPad ? 52 : 44)
            let half = max(24, size * 0.5 + 4)
            let safeFloorY = stageSize.height - safeInsets.bottom - stableReserve - half
            rawY = max(norm.y * stageSize.height, min(safeFloorY, stageSize.height * 0.80))
        } else {
            rawY = norm.y * stageSize.height
        }
        return clampCenter(CGPoint(x: norm.x * stageSize.width, y: rawY))
    }

    private func clampCenter(_ raw: CGPoint) -> CGPoint {
        let half = max(24, size * 0.5 + 4)
        // Portrait uses a stable floor reserve so hiding/showing the bottom bar never jumps orbs onto the taskbar.
        let stableBottomReserve: CGFloat = isLandscape ? bottomReserve : max(bottomReserve, isPad ? 52 : 44)
        let minX = safeInsets.leading + half
        let maxX = max(minX, stageSize.width - safeInsets.trailing - rightReserve - half)
        let minY = safeInsets.top + half
        let maxY = max(minY, stageSize.height - safeInsets.bottom - stableBottomReserve - half)
        return CGPoint(
            x: min(maxX, max(minX, raw.x)),
            y: min(maxY, max(minY, raw.y))
        )
    }

    private func engageImmediateDown() {
        repositionTask?.cancel()
        repositionTask = nil
        guard !buttonSentDown else { return }
        buttonSentDown = true
        store.triggerHapticClick()
        onButton(btn, true)
    }

    var body: some View {
        let activeCenter = repositionMode ? dragCenter : clampedRestingCenter
        let visualPressed = isTouching && !repositionMode

        ZStack {
            Circle()
                .fill(
                    repositionMode
                        ? RemotePalette.primaryBlue.opacity(0.36)
                        : (visualPressed ? Color(white: 0.34).opacity(0.92) : Color(white: 0.22).opacity(0.84))
                )
                .overlay(
                    Circle().strokeBorder(
                        (repositionMode || visualPressed) ? RemotePalette.primaryBlue.opacity(0.95) : Color.white.opacity(0.38),
                        lineWidth: repositionMode ? 1.8 : 1.15
                    )
                )
            UuMouseButtonIcon(zone: zone, size: size * 0.54)
        }
        .frame(width: max(44, size), height: max(44, size))
        .opacity(repositionMode ? 1.0 : opacity)
        .scaleEffect(repositionMode ? 1.14 : (visualPressed ? 0.95 : 1.0))
        .shadow(
            color: repositionMode ? RemotePalette.primaryBlue.opacity(0.45) : Color.black.opacity(0.55),
            radius: repositionMode ? 8 : 4,
            y: 1.5
        )
        .contentShape(Circle())
        .gesture(
            DragGesture(minimumDistance: 0, coordinateSpace: .named("mouseOrbsStage"))
                .updating($gestureActive) { _, state, _ in
                    state = true
                }
                .onChanged { val in
                    if !isTouching {
                        isTouching = true
                        maxMovePt = 0
                        startCenter = clampedRestingCenter
                        dragCenter = startCenter
                        repositionMode = false
                        buttonSentDown = false
                        repositionTask?.cancel()

                        if store.canvasExtraTouchActive {
                            engageImmediateDown()
                        } else {
                            // Unified stationary hold (450ms) unlocks repositioning for Left/Middle/Right;
                            // placing a 2nd finger on canvas at any time before 450ms immediately engages mouse_down for drag-select.
                            repositionTask = Task { @MainActor in
                                try? await Task.sleep(nanoseconds: 450_000_000)
                                guard !Task.isCancelled,
                                      isTouching,
                                      !repositionMode,
                                      !buttonSentDown,
                                      !store.canvasExtraTouchActive,
                                      maxMovePt < 14.0 else { return }
                                repositionMode = true
                                dragCenter = startCenter
                                store.triggerHapticLock()
                            }
                        }
                    }

                    let dist = hypot(val.translation.width, val.translation.height)
                    if dist > maxMovePt { maxMovePt = dist }

                    if repositionMode {
                        dragCenter = clampCenter(
                            CGPoint(
                                x: startCenter.x + val.translation.width,
                                y: startCenter.y + val.translation.height
                            )
                        )
                    } else if !buttonSentDown {
                        if store.canvasExtraTouchActive {
                            engageImmediateDown()
                        } else if maxMovePt >= 14.0 {
                            repositionTask?.cancel()
                            repositionTask = nil
                        }
                    }
                }
                .onEnded { _ in
                    repositionTask?.cancel()
                    repositionTask = nil
                    let wasRepositioning = repositionMode
                    let wasDown = buttonSentDown
                    let moved = maxMovePt
                    isTouching = false
                    repositionMode = false
                    buttonSentDown = false
                    maxMovePt = 0

                    if wasRepositioning {
                        let w = max(1, stageSize.width)
                        let h = max(1, stageSize.height)
                        store.setMouseControlPosition(
                            CGPoint(x: dragCenter.x / w, y: dragCenter.y / h),
                            for: controlId,
                            isLandscape: isLandscape
                        )
                    } else if wasDown {
                        onButton(btn, false)
                    } else if moved < 14.0 {
                        store.triggerHapticClick()
                        onButton(btn, true)
                        onButton(btn, false)
                    }
                }
        )
        .position(x: activeCenter.x, y: activeCenter.y)
        .animation(.spring(response: 0.20, dampingFraction: 0.78), value: repositionMode)
        .onChange(of: store.canvasExtraTouchActive) { active in
            if active && isTouching && !repositionMode && !buttonSentDown {
                engageImmediateDown()
            }
        }
        .onChange(of: gestureActive) { active in
            // System-cancelled gesture fallback: `.onEnded` never runs on iOS system interruption
            if !active && isTouching {
                repositionTask?.cancel()
                repositionTask = nil
                let wasDown = buttonSentDown
                isTouching = false
                repositionMode = false
                buttonSentDown = false
                maxMovePt = 0
                if wasDown {
                    onButton(btn, false)
                }
            }
        }
        .onDisappear {
            repositionTask?.cancel()
            repositionTask = nil
            if buttonSentDown {
                buttonSentDown = false
                onButton(btn, false)
            }
            isTouching = false
            repositionMode = false
        }
    }
}

private struct IOSFloatingMouseScrollTrack: View {
    let opacity: Double
    @ObservedObject var store: RemoteSessionStore
    let isLandscape: Bool
    let isPad: Bool
    let stageSize: CGSize
    let safeInsets: EdgeInsets
    let rightReserve: CGFloat
    let bottomReserve: CGFloat
    let onScroll: (_ dy: Int32) -> Void

    @GestureState private var gestureActive = false
    @State private var isTouching = false
    @State private var scrollLocked = false
    @State private var repositionMode = false
    @State private var maxMovePt: CGFloat = 0
    @State private var startCenter: CGPoint = .zero
    @State private var dragCenter: CGPoint = .zero
    @State private var repositionTask: Task<Void, Never>? = nil

    @State private var wheelThumbOffset: CGFloat = 0
    @State private var lastWheelEmitY: CGFloat = 0
    @State private var lastWheelHapticY: CGFloat = 0
    @State private var lastWheelHapticTs: CFTimeInterval = 0
    @State private var edgeScrollTask: Task<Void, Never>? = nil
    @State private var edgeScrollDir: Int32 = 0

    private let trackW: CGFloat = 28
    private let trackH: CGFloat = 104
    private let thumbH: CGFloat = 36

    private var clampedRestingCenter: CGPoint {
        let norm = store.mouseControlPosition(for: .scroll, isLandscape: isLandscape, isPad: isPad)
        let defaultPos = store.defaultMouseControlPosition(for: .scroll, isLandscape: isLandscape, isPad: isPad)
        let rawY: CGFloat
        if !isLandscape && abs(norm.x - defaultPos.x) < 0.001 && abs(norm.y - defaultPos.y) < 0.001 {
            let stableReserve = max(bottomReserve, isPad ? 52 : 44)
            let halfH = trackH * 0.5 + 6
            let safeFloorY = stageSize.height - safeInsets.bottom - stableReserve - halfH
            rawY = max(norm.y * stageSize.height, min(safeFloorY, stageSize.height * 0.80))
        } else {
            rawY = norm.y * stageSize.height
        }
        return clampCenter(CGPoint(x: norm.x * stageSize.width, y: rawY))
    }

    private func clampCenter(_ raw: CGPoint) -> CGPoint {
        let halfW = max(22, trackW * 0.5 + 8)
        let halfH = trackH * 0.5 + 6
        // Portrait uses a stable floor reserve so hiding/showing the bottom bar never jumps the scroll track.
        let stableBottomReserve: CGFloat = isLandscape ? bottomReserve : max(bottomReserve, isPad ? 52 : 44)
        let minX = safeInsets.leading + halfW
        let maxX = max(minX, stageSize.width - safeInsets.trailing - rightReserve - halfW)
        let minY = safeInsets.top + halfH
        let maxY = max(minY, stageSize.height - safeInsets.bottom - stableBottomReserve - halfH)
        return CGPoint(
            x: min(maxX, max(minX, raw.x)),
            y: min(maxY, max(minY, raw.y))
        )
    }

    private func stopEdgeScroll() {
        edgeScrollTask?.cancel()
        edgeScrollTask = nil
        edgeScrollDir = 0
    }

    private func emitGentleScrollTick() {
        guard store.keyClickHaptic else { return }
        UIImpactFeedbackGenerator(style: .soft).impactOccurred(intensity: 0.42)
    }

    private func emitScrollHapticIfReady(currentY: CGFloat) {
        let now = CACurrentMediaTime()
        if abs(currentY - lastWheelHapticY) >= 24.0 && (now - lastWheelHapticTs) >= 0.12 {
            lastWheelHapticY = currentY
            lastWheelHapticTs = now
            emitGentleScrollTick()
        }
    }

    private func updateEdgeScroll(dir: Int32) {
        if dir == 0 {
            stopEdgeScroll()
            return
        }
        guard dir != edgeScrollDir else { return }
        stopEdgeScroll()
        edgeScrollDir = dir
        // Fire ONLY ONE soft boundary tick on entry (no continuous buzzing while holding at edge)
        emitGentleScrollTick()
        edgeScrollTask = Task { @MainActor in
            try? await Task.sleep(nanoseconds: 140_000_000)
            while !Task.isCancelled {
                onScroll(dir * 90)
                try? await Task.sleep(nanoseconds: 65_000_000)
            }
        }
    }

    var body: some View {
        let maxTravel = (trackH - thumbH) * 0.5 - 3
        let activeCenter = repositionMode ? dragCenter : clampedRestingCenter

        ZStack {
            RoundedRectangle(cornerRadius: 8, style: .continuous)
                .fill(repositionMode ? RemotePalette.primaryBlue.opacity(0.32) : Color(white: 0.22).opacity(0.86))
                .overlay(
                    RoundedRectangle(cornerRadius: 8, style: .continuous)
                        .strokeBorder(
                            repositionMode ? RemotePalette.primaryBlue.opacity(0.95) : Color.white.opacity(0.38),
                            lineWidth: repositionMode ? 1.8 : 1.1
                        )
                )
                .frame(width: trackW, height: trackH)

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
            .background(Color(white: 0.90), in: RoundedRectangle(cornerRadius: 6, style: .continuous))
            .offset(y: wheelThumbOffset)
        }
        .frame(width: max(44, trackW), height: max(44, trackH))
        .opacity(repositionMode ? 1.0 : opacity)
        .scaleEffect(repositionMode ? 1.08 : 1.0)
        .shadow(
            color: repositionMode ? RemotePalette.primaryBlue.opacity(0.45) : Color.black.opacity(0.55),
            radius: repositionMode ? 8 : 4,
            y: 1.5
        )
        .contentShape(Rectangle())
        .gesture(
            DragGesture(minimumDistance: 0, coordinateSpace: .named("mouseOrbsStage"))
                .updating($gestureActive) { _, state, _ in
                    state = true
                }
                .onChanged { val in
                    if !isTouching {
                        isTouching = true
                        scrollLocked = false
                        repositionMode = false
                        maxMovePt = 0
                        lastWheelEmitY = 0
                        lastWheelHapticY = 0
                        startCenter = clampedRestingCenter
                        dragCenter = startCenter
                        repositionTask?.cancel()
                        repositionTask = Task { @MainActor in
                            try? await Task.sleep(nanoseconds: 420_000_000)
                            guard !Task.isCancelled,
                                  isTouching,
                                  !scrollLocked,
                                  !repositionMode,
                                  !store.canvasExtraTouchActive,
                                  maxMovePt < 14.0 else { return }
                            repositionMode = true
                            dragCenter = startCenter
                            store.triggerHapticLock()
                        }
                    }

                    let dist = hypot(val.translation.width, val.translation.height)
                    if dist > maxMovePt { maxMovePt = dist }

                    if repositionMode {
                        dragCenter = clampCenter(
                            CGPoint(
                                x: startCenter.x + val.translation.width,
                                y: startCenter.y + val.translation.height
                            )
                        )
                        return
                    }

                    if !scrollLocked && abs(val.translation.height) >= 14.0 {
                        scrollLocked = true
                        repositionTask?.cancel()
                        repositionTask = nil
                    } else if !scrollLocked && maxMovePt >= 14.0 {
                        repositionTask?.cancel()
                        repositionTask = nil
                    }

                    guard scrollLocked else { return }
                    let clamped = min(maxTravel, max(-maxTravel, val.translation.height))
                    wheelThumbOffset = clamped
                    let step: CGFloat = 8.0
                    let delta = val.translation.height - lastWheelEmitY
                    if abs(delta) >= step {
                        let ticks = Int32(delta / step)
                        onScroll(-ticks * 90)
                        emitScrollHapticIfReady(currentY: val.translation.height)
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
                    repositionTask?.cancel()
                    repositionTask = nil
                    stopEdgeScroll()
                    let wasRepositioning = repositionMode
                    isTouching = false
                    scrollLocked = false
                    repositionMode = false
                    maxMovePt = 0
                    lastWheelEmitY = 0
                    lastWheelHapticY = 0

                    if wasRepositioning {
                        let w = max(1, stageSize.width)
                        let h = max(1, stageSize.height)
                        store.setMouseControlPosition(
                            CGPoint(x: dragCenter.x / w, y: dragCenter.y / h),
                            for: .scroll,
                            isLandscape: isLandscape
                        )
                    } else {
                        withAnimation(.spring(response: 0.24, dampingFraction: 0.72)) {
                            wheelThumbOffset = 0
                        }
                    }
                }
        )
        .position(x: activeCenter.x, y: activeCenter.y)
        .animation(.spring(response: 0.20, dampingFraction: 0.78), value: repositionMode)
        .onChange(of: gestureActive) { active in
            if !active && isTouching {
                repositionTask?.cancel()
                repositionTask = nil
                stopEdgeScroll()
                isTouching = false
                scrollLocked = false
                repositionMode = false
                maxMovePt = 0
                lastWheelEmitY = 0
                lastWheelHapticY = 0
                withAnimation(.spring(response: 0.24, dampingFraction: 0.72)) {
                    wheelThumbOffset = 0
                }
            }
        }
        .onDisappear {
            repositionTask?.cancel()
            repositionTask = nil
            stopEdgeScroll()
            isTouching = false
            repositionMode = false
        }
    }
}

/// 3-Step Interactive Onboarding Guide Overlay (Flat Standard UI).
struct IOSOnboardingGuideOverlay: View {
    @Binding var step: Int
    let onDismiss: () -> Void

    var body: some View {
        let currentStep = max(0, min(2, step))
        ZStack {
            Color.black.opacity(0.84).ignoresSafeArea()

            GeometryReader { geo in
                let isLandscape = geo.size.width > geo.size.height
                let barName = isLandscape ? "侧栏" : "底栏"
                let sidePad: CGFloat = isLandscape ? 28 : 20
                // Keep Step 2 / Step 3 strictly below top-left HUD zone inside the safe area.
                let topHudClearance: CGFloat = isLandscape ? 20 : 48
                let bottomPad: CGFloat = isLandscape ? 14 : 24

                VStack(spacing: 0) {
                    // Unified title matching menu item ("操控指南")
                    Text("操控指南")
                        .font(.system(size: isLandscape ? 16 : 18, weight: .bold))
                        .foregroundStyle(.white)
                        .padding(.top, topHudClearance)

                    Spacer(minLength: isLandscape ? 12 : 20)

                    Group {
                        if currentStep == 0 {
                            VStack(spacing: isLandscape ? 12 : 18) {
                                HStack(spacing: isLandscape ? 26 : 22) {
                                    gestureBadge("hand.point.up.left", "直触滑动滚轮")
                                    gestureBadge("hand.tap", "长按拖动")
                                    gestureBadge("arrow.up.and.down", "双击拖拽/双指缩放")
                                }
                                Text("屏幕触控：轻点左键 · 滑动滚轮 · 长按拖动 · 三指长按右键 · 三指轻点切换虚拟鼠标 · 双指缩放\n鼠标指针：单指控光标 · 双指轻点右键 · 长按悬浮鼠标按键可拖移")
                                    .font(.system(size: 11.5))
                                    .foregroundStyle(RemotePalette.textSecondary)
                                    .multilineTextAlignment(.center)
                                    .frame(maxWidth: 520)
                            }
                        } else if currentStep == 1 {
                            VStack(spacing: isLandscape ? 10 : 14) {
                                HStack(spacing: 6) {
                                    hotZone(Color.orange.opacity(0.84), "返回与隐藏", "\(barName)一键隐藏为小悬浮钮或退出")
                                    hotZone(Color.green.opacity(0.78), "三模键盘", "支持单次粘滞 Ctrl/Shift 与符号直出")
                                    hotZone(RemotePalette.primaryBlue.opacity(0.86), "指针速度调节", "操作面板内可自由调节指针灵敏度")
                                }
                                .frame(maxWidth: isLandscape ? 580 : .infinity)
                                .frame(height: isLandscape ? 78 : 92)
                                .clipShape(RoundedRectangle(cornerRadius: 12, style: .continuous))
                            }
                        } else {
                            VStack(spacing: isLandscape ? 10 : 14) {
                                Image(systemName: "gamecontroller.fill")
                                    .font(.system(size: isLandscape ? 28 : 34))
                                    .foregroundStyle(RemotePalette.primaryBlue)
                                Text("控制中心开启按键映射")
                                    .font(.system(size: isLandscape ? 15.5 : 17, weight: .bold))
                                    .foregroundStyle(.white)
                                Text("在\(barName)打开控制中心，内置办公与游戏预设方案，支持自由调整按键布局、透明度与组合键。")
                                    .font(.system(size: 12))
                                    .foregroundStyle(RemotePalette.textSecondary)
                                    .multilineTextAlignment(.center)
                                    .frame(maxWidth: 460)
                            }
                        }
                    }
                    .id(currentStep)
                    .transition(.opacity)
                    .padding(.horizontal, sidePad)

                    Spacer(minLength: isLandscape ? 12 : 24)

                    // Single stable step-navigation footer with explicit `.id(currentStep)` to prevent
                    // duplicate "下一步" ghost buttons during rapid step switching.
                    HStack(spacing: 10) {
                        if currentStep > 0 {
                            Button {
                                withAnimation(.easeOut(duration: 0.16)) {
                                    step = max(0, currentStep - 1)
                                }
                            } label: {
                                Image(systemName: "chevron.left")
                                    .foregroundStyle(.white)
                                    .frame(width: 34, height: 34)
                                    .background(RemotePalette.cardSurfaceAlt, in: Circle())
                            }
                            .buttonStyle(.plain)
                        }
                        Button {
                            if currentStep < 2 {
                                withAnimation(.easeOut(duration: 0.16)) {
                                    step = min(2, currentStep + 1)
                                }
                            } else {
                                onDismiss()
                            }
                        } label: {
                            Text(currentStep == 0 ? "下一步 (1/3)" : (currentStep == 1 ? "下一步 (2/3)" : "知道了 (3/3)"))
                                .font(.system(size: 13, weight: .semibold))
                                .foregroundStyle(.white)
                                .padding(.horizontal, 20)
                                .padding(.vertical, 8)
                                .background(RemotePalette.primaryBlue, in: Capsule())
                        }
                        .buttonStyle(.plain)
                    }
                    .id(currentStep)
                    .transition(.opacity)
                    .padding(.bottom, bottomPad)
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity)
                .animation(.easeOut(duration: 0.16), value: currentStep)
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
    @ObservedObject private var telemetryStore: QlinkTelemetryStore
    @State private var viewToolsReceipt: ToolRequestReceipt
    let onDismiss: () -> Void

    init(
        deviceName: String,
        hubWsUrl: String,
        targetId: String,
        forceRelay: Bool,
        bridge: QlinkBridge,
        onDismiss: @escaping () -> Void
    ) {
        self.deviceName = deviceName
        self.hubWsUrl = hubWsUrl
        self.targetId = targetId
        self.forceRelay = forceRelay
        self.bridge = bridge
        self._telemetryStore = ObservedObject(wrappedValue: bridge.telemetryStore)
        self._viewToolsReceipt = State(initialValue: bridge.captureToolsRequestReceipt())
        self.onDismiss = onDismiss
    }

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
        let receipt = bridge.captureToolsRequestReceipt(ownedBy: viewToolsReceipt)
        guard bridge.isToolsRequestCurrent(receipt) else { return }
        loading = true
        statusBanner = nil
        loadError = nil
        Task {
            do {
                let listing = try await bridge.listRemoteDir(hubUrl: hubWsUrl, targetId: targetId, remotePath: path, forceRelay: forceRelay, receipt: receipt)
                guard bridge.isToolsRequestCurrent(receipt) else { return }
                remotePath = listing.path
                entries = listing.entries.sorted { a, b in
                    if a.is_dir != b.is_dir { return a.is_dir }
                    return a.name.localizedCaseInsensitiveCompare(b.name) == .orderedAscending
                }
            } catch {
                guard bridge.isToolsRequestCurrent(receipt), !(error is CancellationError) else { return }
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

            if bridge.isToolsRequestCurrent(viewToolsReceipt), let prog = telemetryStore.activeFileTransfer, prog.state == "running" {
                VStack(alignment: .leading, spacing: 6) {
                    HStack(spacing: 8) {
                        ProgressView().scaleEffect(0.75)
                        Text("\(prog.direction == "upload" ? "上传中" : "下载中") · \(prog.name)")
                            .font(.system(size: 12.5, weight: .semibold))
                            .foregroundStyle(RemotePalette.lightTextPrimary)
                            .lineLimit(1)
                        Spacer()
                        Button {
                            bridge.pauseFileTransfer(prog)
                        } label: {
                            Text("暂停")
                                .font(.system(size: 11, weight: .semibold))
                                .foregroundStyle(.white)
                                .padding(.horizontal, 10)
                                .padding(.vertical, 4)
                                .background(Color.orange, in: Capsule())
                        }
                        .buttonStyle(.plain)
                        .disabled(prog.toolsGeneration == nil)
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
                                let receipt = bridge.captureToolsRequestReceipt(ownedBy: viewToolsReceipt)
                                guard bridge.isToolsRequestCurrent(receipt) else { return }
                                Task {
                                    do {
                                        let bytes = try await bridge.downloadRemoteFile(hubUrl: hubWsUrl, targetId: targetId, remotePath: next, localPath: partDst.path, forceRelay: forceRelay, receipt: receipt)
                                        guard bridge.isToolsRequestCurrent(receipt) else { return }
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
                                        guard bridge.isToolsRequestCurrent(receipt), !(error is CancellationError) else { return }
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
        .preferredColorScheme(.light)
        .environment(\.colorScheme, .light)
        .sheet(item: Binding(
            get: { shareFileUrl.map { LightShareURL(url: $0) } },
            set: { if $0 == nil { shareFileUrl = nil } }
        )) { item in
            LightShareSheet(items: [item.url])
        }
        .fileImporter(isPresented: $showDocPicker, allowedContentTypes: [.item]) { res in
            guard case .success(let url) = res else { return }
            let receipt = bridge.captureToolsRequestReceipt(ownedBy: viewToolsReceipt)
            guard bridge.isToolsRequestCurrent(receipt) else { return }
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
                    let bytes = try await bridge.uploadLocalFile(hubUrl: hubWsUrl, targetId: targetId, localPath: tmp.path, remotePath: remoteDest, forceRelay: forceRelay, receipt: receipt)
                    guard bridge.isToolsRequestCurrent(receipt) else { return }
                    inProgress.removeAll { $0 == "上传中：\(name)" }
                    sent.insert("\(name) (\(max(1, bytes / 1024)) KB)", at: 0)
                    statusBanner = "上传成功：\(name)"
                } catch {
                    guard bridge.isToolsRequestCurrent(receipt), !(error is CancellationError) else { return }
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
    @State private var terminalOwner = UUID()
    @State private var terminalTicket: UInt64? = nil
    private let terminalSessionId = "ios-main"

    private var ownsOutput: Bool {
        bridge.ptyMatches(targetId: targetId, sessionId: terminalSessionId, owner: terminalOwner)
    }

    private var terminalOutput: String { ownsOutput ? bridge.ptyOutput : "" }
    private var terminalError: String? { ownsOutput ? bridge.ptyError : nil }

    private var terminalDisconnected: Bool {
        guard ownsOutput else { return false }
        if bridge.ptyPhase == .exited { return true }
        guard let ticket = terminalTicket, bridge.ptyPhase != .failed else { return false }
        return !bridge.ptyMatches(targetId: targetId, sessionId: terminalSessionId,
                                  owner: terminalOwner, requestTicket: ticket)
    }

    private var terminalFailed: Bool { ownsOutput && (terminalError != nil || bridge.ptyPhase == .failed) }

    private var displayedTerminalError: String? {
        terminalError ?? (terminalFailed ? "终端连接失败" : (terminalDisconnected ? "终端连接已断开" : nil))
    }

    private var canSend: Bool {
        guard let ticket = terminalTicket, bridge.ptyConnected else { return false }
        return bridge.ptyMatches(targetId: targetId, sessionId: terminalSessionId,
                                 owner: terminalOwner, requestTicket: ticket)
    }

    private var terminalTitle: String {
        if canSend { return "远程终端 (已连接)" }
        if terminalFailed { return "远程终端 (连接失败)" }
        if terminalDisconnected { return "远程终端 (已断开)" }
        return "远程终端 (连接中...)"
    }

    var body: some View {
        VStack(spacing: 0) {
            RemoteDrawerHeaderView(
                title: terminalTitle,
                onBack: {
                    closeOwnedTerminal()
                    onDismiss()
                }
            )

            if let err = displayedTerminalError {
                HStack(spacing: 8) {
                    Text(err)
                        .font(.system(size: 11.5))
                        .foregroundStyle(Color(red: 1.0, green: 0.48, blue: 0.46))
                        .lineLimit(2)
                    Spacer()
                    Button("重试连接") {
                        closeOwnedTerminal()
                        terminalTicket = nil
                        terminalOwner = UUID()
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
                    Text(terminalOutput.isEmpty
                         ? (canSend ? "等待终端输出..." : (displayedTerminalError != nil ? "终端未连接" : "正在连接 Windows ConPTY 持久化终端..."))
                         : terminalOutput)
                        .font(.system(size: 11.5, design: .monospaced))
                        .foregroundStyle(Color(red: 0.90, green: 0.93, blue: 0.96))
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .padding(10)
                        .id("bottom")
                }
                .onChange(of: terminalOutput.count) { _ in
                    proxy.scrollTo("bottom", anchor: .bottom)
                }
            }

            HStack(spacing: 6) {
                ForEach([("Ctrl+C", "\u{03}"), ("Tab", "\t"), ("Esc", "\u{1B}"), ("Clear", "cls\r\n")], id: \.0) { lbl, seq in
                    Button(lbl) { sendOwned(seq) }
                        .disabled(!canSend)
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
                    .disabled(!canSend)
                    .font(.system(size: 13, weight: .semibold))
                    .foregroundStyle(.white)
                    .padding(.horizontal, 14)
                    .padding(.vertical, 9)
                    .background(RemotePalette.primaryBlue, in: RoundedRectangle(cornerRadius: 8))
            }
            .padding(10)
        }
        .background(Color(red: 0.05, green: 0.067, blue: 0.09).ignoresSafeArea())
        .preferredColorScheme(.dark)
        .task(id: "\(targetId)|\(terminalOwner.uuidString)") {
            let owner = terminalOwner
            let target = targetId
            terminalTicket = nil
            // The session is persistent per target; the UI owner and native ticket are per request.
            let ticket = await bridge.openPtyTicket(hubUrl: hubWsUrl, targetId: target,
                                                     sessionId: terminalSessionId, cols: 90, rows: 28,
                                                     forceRelay: forceRelay, owner: owner)
            guard !Task.isCancelled, terminalOwner == owner, targetId == target else {
                bridge.closePty(targetId: target, sessionId: terminalSessionId, owner: owner, requestTicket: ticket)
                return
            }
            terminalTicket = ticket
        }
        .onChange(of: targetId) { _ in cmdDraft = "" }
        .onDisappear { closeOwnedTerminal() }
    }

    private func closeOwnedTerminal() {
        bridge.closePty(targetId: targetId, sessionId: terminalSessionId,
                        owner: terminalOwner, requestTicket: terminalTicket)
    }

    private func sendOwned(_ data: String) {
        guard canSend, let ticket = terminalTicket else { return }
        bridge.writePty(data, targetId: targetId, sessionId: terminalSessionId,
                        owner: terminalOwner, requestTicket: ticket)
    }

    private func sendCmd() {
        guard canSend else { return }
        let line = cmdDraft + "\r\n"
        sendOwned(line)
        cmdDraft = ""
    }
}

/// Real QUIC Port Forward Sheet (Flat Standard UI)
struct IOSPortForwardSheet: View {
    let hubWsUrl: String
    let targetId: String
    let forceRelay: Bool
    @ObservedObject var bridge: QlinkBridge
    let onDismiss: () -> Void
    @State private var viewToolsReceipt: ToolRequestReceipt

    init(hubWsUrl: String, targetId: String, forceRelay: Bool, bridge: QlinkBridge, onDismiss: @escaping () -> Void) {
        self.hubWsUrl = hubWsUrl
        self.targetId = targetId
        self.forceRelay = forceRelay
        self.bridge = bridge
        self.onDismiss = onDismiss
        self._viewToolsReceipt = State(initialValue: bridge.captureToolsRequestReceipt())
    }

    @State private var localPortStr = "18080"
    @State private var remoteHost = "127.0.0.1"
    @State private var remotePortStr = "8080"
    @State private var feedback: String? = nil

    var body: some View {
        let scopedForwards = bridge.isToolsRequestCurrent(viewToolsReceipt) ? bridge.portForwards : []
        return VStack(spacing: 0) {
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
                            let receipt = bridge.captureToolsRequestReceipt(ownedBy: viewToolsReceipt)
                            let host = remoteHost
                            guard bridge.isToolsRequestCurrent(receipt) else { return }
                            Task {
                                do {
                                    let entry = try await bridge.startPortForward(hubUrl: hubWsUrl, targetId: targetId, localPort: lp, remoteHost: host, remotePort: rp, forceRelay: forceRelay, receipt: receipt)
                                    guard bridge.isToolsRequestCurrent(receipt) else { return }
                                    feedback = "隧道已建立：\(entry.summary)"
                                } catch {
                                    guard bridge.isToolsRequestCurrent(receipt), !(error is CancellationError) else { return }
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

                    RemoteSectionHeader(title: "运行中的隧道 (\(scopedForwards.count))")
                    VStack(spacing: 0) {
                        if scopedForwards.isEmpty {
                            Text("暂无活跃端口映射").font(.system(size: 12.5)).foregroundStyle(RemotePalette.textSecondary)
                                .frame(maxWidth: .infinity).padding(14)
                        } else {
                            ForEach(scopedForwards) { pf in
                                HStack {
                                    VStack(alignment: .leading, spacing: 2) {
                                        Text(pf.summary).font(.system(size: 13, weight: .medium)).foregroundStyle(.white)
                                        Text("本机访问 http://127.0.0.1:\(pf.localPort)").font(.system(size: 11)).foregroundStyle(RemotePalette.textSecondary)
                                    }
                                    Spacer()
                                    Button("停止") { bridge.stopPortForward(pf) }
                                        .disabled(pf.toolsGeneration == nil)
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
        .preferredColorScheme(.dark)
    }
}

/// Standard "更多工具" Sheet (Reorderable + WoL/Reboot/Shutdown, Zero Liquid Glass).
struct IOSLightMoreToolsSheet: View {
    let online: Bool
    let remoteControlAvailable: Bool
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
                            toolRow(key: key, idx: idx, enabled: toolEnabled(key))
                            if idx < 2 { Divider().padding(.horizontal, 14) }
                        }
                    }
                    .background(Color.white, in: RoundedRectangle(cornerRadius: 12))

                    VStack(spacing: 0) {
                        ForEach(Array(toolOrder.dropFirst(3).enumerated()), id: \.element) { offset, key in
                            let idx = offset + 3
                            toolRow(key: key, idx: idx, enabled: toolEnabled(key))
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

    private func toolEnabled(_ key: String) -> Bool {
        switch key {
        case "files": return online
        case "wol": return !online
        default: return remoteControlAvailable
        }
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
        .disabled(!enabled && !reordering)
    }
}
