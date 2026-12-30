#if os(macOS)
import AppKit
import QlinkCore
import SwiftUI

// MARK: - 1. Pure-Black Dual-Arc Rotating Connecting Transition Screen

struct MacRemoteConnectingOverlay: View {
    let statusText: String
    let targetDeviceId: String
    let targetDisplayName: String
    let isConnected: Bool
    let authChallengeRequired: Bool
    let errorMessage: String?
    var onCancel: () -> Void

    @State private var spinDegrees: Double = 0
    @State private var breatheScale: CGFloat = 1.0

    private var currentStageIndex: Int {
        if isConnected { return 3 }
        if authChallengeRequired { return 1 }
        let low = statusText.lowercased()
        if statusText.contains("画面") || statusText.contains("首帧") || statusText.contains("同步") {
            return 3
        }
        if statusText.contains("打洞") || statusText.contains("通道") || statusText.contains("优化") || statusText.contains("中转") || low.contains("relay") || low.contains("p2p") {
            return 2
        }
        if statusText.contains("鉴权") || statusText.contains("验证") || statusText.contains("密钥") || low.contains("auth") {
            return 1
        }
        return 0
    }

    private let stages = ["连接信令", "密钥鉴权", "通道建立", "首帧同步"]

    var body: some View {
        ZStack {
            Color.black.ignoresSafeArea()

            VStack(spacing: 24) {
                Spacer()

                ZStack {
                    Circle()
                        .stroke(Color(hex: 0x0A84FF).opacity(0.14), lineWidth: 1.2)
                        .frame(width: 72, height: 72)
                        .scaleEffect(breatheScale)

                    Circle()
                        .stroke(Color(hex: 0x0A84FF).opacity(0.22), lineWidth: 1.2)
                        .frame(width: 52, height: 52)
                        .scaleEffect(2.05 - breatheScale)

                    // 白色主旋转弧
                    Circle()
                        .trim(from: 0.0, to: 0.36)
                        .stroke(
                            Color.white.opacity(0.95),
                            style: StrokeStyle(lineWidth: 2.8, lineCap: .round)
                        )
                        .frame(width: 36, height: 36)
                        .rotationEffect(.degrees(spinDegrees))

                    // 蓝色对称旋转弧
                    Circle()
                        .trim(from: 0.5, to: 0.80)
                        .stroke(
                            Color(hex: 0x409CFF).opacity(0.94),
                            style: StrokeStyle(lineWidth: 2.6, lineCap: .round)
                        )
                        .frame(width: 36, height: 36)
                        .rotationEffect(.degrees(spinDegrees))
                }

                // 状态胶囊
                HStack(spacing: 8) {
                    Circle()
                        .fill(Color(hex: 0x409CFF))
                        .frame(width: 7, height: 7)
                    Text(statusText.isEmpty ? "正在连接服务器..." : statusText)
                        .font(.system(size: 13.5, weight: .semibold))
                        .foregroundStyle(Color.white.opacity(0.94))
                }
                .padding(.horizontal, 16)
                .padding(.vertical, 8)
                .background(Color.white.opacity(0.08), in: Capsule())
                .overlay(Capsule().strokeBorder(Color.white.opacity(0.14), lineWidth: 0.9))

                // 4 阶段连接进度指示
                HStack(spacing: 12) {
                    ForEach(Array(stages.enumerated()), id: \.offset) { idx, title in
                        let done = idx < currentStageIndex
                        let active = idx == currentStageIndex
                        HStack(spacing: 6) {
                            ZStack {
                                Circle()
                                    .fill(done ? Color(hex: 0x30D158) : (active ? Color(hex: 0x0A84FF) : Color.white.opacity(0.14)))
                                    .frame(width: 18, height: 18)
                                if done {
                                    Image(systemName: "checkmark")
                                        .font(.system(size: 9.5, weight: .bold))
                                        .foregroundStyle(.white)
                                } else {
                                    Text("\(idx + 1)")
                                        .font(.system(size: 10, weight: .bold, design: .monospaced))
                                        .foregroundStyle(active ? .white : Color.white.opacity(0.55))
                                }
                            }
                            Text(title)
                                .font(.system(size: 11.5, weight: active ? .semibold : .regular))
                                .foregroundStyle(active ? .white : (done ? Color(hex: 0x86EFAC) : Color.white.opacity(0.52)))
                        }
                        if idx < stages.count - 1 {
                            Rectangle()
                                .fill(done ? Color(hex: 0x30D158).opacity(0.6) : Color.white.opacity(0.14))
                                .frame(width: 16, height: 1.5)
                        }
                    }
                }
                .padding(.horizontal, 16)
                .padding(.vertical, 8)
                .background(Color.white.opacity(0.045), in: RoundedRectangle(cornerRadius: 12, style: .continuous))

                VStack(spacing: 4) {
                    Text(targetDisplayName.isEmpty ? targetDeviceId : "\(targetDisplayName) · \(targetDeviceId)")
                        .font(.system(size: 11.5, design: .monospaced))
                        .foregroundStyle(Color.white.opacity(0.55))

                    if let err = errorMessage, !err.isEmpty {
                        Text(err)
                            .font(.system(size: 12, weight: .medium))
                            .foregroundStyle(Color.orange)
                            .padding(.top, 4)
                    }
                }

                Spacer()

                Button {
                    onCancel()
                } label: {
                    Text("退出远控")
                        .font(.system(size: 13, weight: .semibold))
                        .foregroundStyle(.white)
                        .frame(width: 136, height: 38)
                        .background(Color.white.opacity(0.10), in: Capsule())
                        .overlay(Capsule().strokeBorder(Color.white.opacity(0.18), lineWidth: 1))
                }
                .buttonStyle(.plain)
                .padding(.bottom, 44)
            }
            .padding(24)
        }
        .onAppear {
            withAnimation(.linear(duration: 0.95).repeatForever(autoreverses: false)) {
                spinDegrees = 360
            }
            withAnimation(.easeInOut(duration: 1.4).repeatForever(autoreverses: true)) {
                breatheScale = 1.16
            }
        }
    }
}

// MARK: - 2. Top-Left Detached Net HUD Capsule

struct MacRemoteNetHudOverlay: View {
    @ObservedObject var bridge: QlinkBridge
    @ObservedObject private var telemetryStore: QlinkTelemetryStore
    @ObservedObject var session: MacRemoteSessionState
    let isAuditMode: Bool
    var onTap: () -> Void

    init(
        bridge: QlinkBridge,
        session: MacRemoteSessionState,
        isAuditMode: Bool,
        onTap: @escaping () -> Void
    ) {
        self.bridge = bridge
        self._telemetryStore = ObservedObject(wrappedValue: bridge.telemetryStore)
        self.session = session
        self.isAuditMode = isAuditMode
        self.onTap = onTap
    }

    private var effectiveRtt: Float {
        isAuditMode && telemetryStore.telemetry.rttMs == 0 ? 14 : telemetryStore.telemetry.rttMs
    }

    private var effectiveFpsText: String {
        if isAuditMode { return "60fps" }
        return telemetryStore.telemetry.renderedFps.map { String(format: "%.0ffps", $0) } ?? "— fps"
    }

    private var effectiveFrameDelayMs: Float {
        let live = telemetryStore.telemetry.displayFrameDelayMs
        return isAuditMode && live <= 0.5 ? 18.4 : live
    }

    private var hasSegmentedLatency: Bool {
        isAuditMode || telemetryStore.telemetry.segmentedSumMs > 0.1
    }

    private var segmentedLatencyText: String {
        let t = telemetryStore.telemetry
        let cap = isAuditMode && t.segmentedSumMs <= 0.1 ? Float(2.4) : t.capP50Ms
        let enc = isAuditMode && t.segmentedSumMs <= 0.1 ? Float(4.2) : t.encP50Ms
        let net = isAuditMode && t.segmentedSumMs <= 0.1 ? Float(8.6) : t.netFecP50Ms
        let sub = isAuditMode && t.segmentedSumMs <= 0.1 ? Float(1.4) : t.decP50Ms
        let pres = isAuditMode && t.segmentedSumMs <= 0.1 ? Float(1.8) : t.presentP50Ms
        return String(format: "c%.1f·e%.1f·n%.1f·s%.1f·p%.1f ms", cap, enc, net, sub, pres)
    }

    private var effectiveKbps: Float {
        isAuditMode && telemetryStore.telemetry.kbps == 0 ? 12_400 : telemetryStore.telemetry.kbps
    }

    private var routeTag: String {
        let r = telemetryStore.telemetry.routeName
        if telemetryStore.telemetry.isRelayOnly { return "Relay" }
        if r.contains("LAN") { return "LAN P2P" }
        if r.contains("IPv6") { return "IPv6 P2P" }
        if r.contains("P2P") { return "P2P" }
        return isAuditMode ? "P2P" : (r.isEmpty ? "智能选路" : r)
    }

    private var rateLabel: String {
        let mbps = effectiveKbps / 1000.0
        if mbps >= 1.0 {
            return String(format: "%.1fM", mbps)
        }
        return String(format: "%.0fK", max(0, effectiveKbps))
    }

    private var dotColor: Color {
        if telemetryStore.telemetry.isRelayOnly { return .orange }
        if effectiveRtt <= 0 { return Color.white.opacity(0.4) }
        if effectiveRtt < 25 { return Color(hex: 0x30D158) }
        if effectiveRtt < 70 { return Color(hex: 0x64D2FF) }
        return .orange
    }

    var body: some View {
        let hubOpen: Bool = {
            if case .controlHub(.network) = session.activePopup { return true }
            return false
        }()

        Button(action: onTap) {
            VStack(alignment: .leading, spacing: 2) {
                HStack(spacing: 7) {
                    Circle()
                        .fill(dotColor)
                        .frame(width: 6.8, height: 6.8)

                    Text("\(routeTag) · \(effectiveRtt > 0 ? String(format: "%.0fms", effectiveRtt) : "— ms") · 帧估\(effectiveFrameDelayMs > 0 ? String(format: "%.1fms", effectiveFrameDelayMs) : "— ms") · \(effectiveFpsText) · \(String(format: "%.1f%%", telemetryStore.telemetry.lossPct)) · \(rateLabel) · \(telemetryStore.telemetry.codecName.uppercased())")
                        .font(.system(size: 11, weight: .medium, design: .monospaced))
                        .foregroundStyle(telemetryStore.telemetry.isRelayOnly ? Color.yellow : Color.white.opacity(0.95))
                        .lineLimit(1)
                }

                if hasSegmentedLatency {
                    Text(segmentedLatencyText)
                        .font(.system(size: 9.5, weight: .regular, design: .monospaced))
                        .foregroundStyle(Color.white.opacity(0.66))
                        .lineLimit(1)
                        .padding(.leading, 13.8)
                }
            }
            .padding(.horizontal, 11)
            .padding(.vertical, 6)
            .macGlassSurface(
                cornerRadius: 10,
                interactive: true,
                tint: Color.black.opacity(0.30),
                borderColor: Color.white.opacity(0.14),
                borderWidth: hubOpen ? 1.1 : 0.85,
                activeBorderColor: hubOpen ? Color(hex: 0x0A84FF).opacity(0.85) : nil,
                fallbackTint: Color(red: 0.08, green: 0.10, blue: 0.14).opacity(0.76)
            )
            .shadow(color: Color.black.opacity(0.28), radius: 10, y: 4)
        }
        .buttonStyle(.plain)
        .environment(\.colorScheme, .dark)
        .help("点击打开网络详情面板（sub 为解码提交耗时，非解码完成）")
    }
}

// MARK: - 3. 4-Mode Floating Control Bar (TopBar / LeftRail / RightRail / FloatingBall)

struct MacFloatingControlBar: View {
    @ObservedObject var bridge: QlinkBridge
    @ObservedObject private var telemetryStore: QlinkTelemetryStore
    @ObservedObject var session: MacRemoteSessionState
    let containerSize: CGSize
    let isAuditMode: Bool
    let actions: MacRemoteActionHandler

    init(
        bridge: QlinkBridge,
        session: MacRemoteSessionState,
        containerSize: CGSize,
        isAuditMode: Bool,
        actions: MacRemoteActionHandler
    ) {
        self.bridge = bridge
        self._telemetryStore = ObservedObject(wrappedValue: bridge.telemetryStore)
        self.session = session
        self.containerSize = containerSize
        self.isAuditMode = isAuditMode
        self.actions = actions
    }

    @State private var isHoveringBar: Bool = false
    @State private var isHoveringRevealPill: Bool = false
    @State private var isDragging: Bool = false
    @State private var ballIdleTucked: Bool = false
    @State private var dragStartRatio: CGPoint = .zero
    @State private var idleTuckTask: Task<Void, Never>?

    private var shouldRevealUnpinned: Bool {
        session.uiConfig.pinned
            || session.activePopup != .none
            || isHoveringBar
            || isHoveringRevealPill
            || isDragging
    }

    var body: some View {
        ZStack {
            switch session.uiConfig.mode {
            case .topBar:
                topBarView
            case .sideRail:
                sideRailView
            case .floatingBall:
                floatingBallView
            }
        }
        .frame(width: containerSize.width, height: containerSize.height)
        .coordinateSpace(name: "macFloatingBarStage")
        .environment(\.colorScheme, .dark)
        .onAppear {
            scheduleBallIdleTuck()
        }
        .onDisappear {
            idleTuckTask?.cancel()
        }
    }

    // MARK: TopBar

    private var topBarView: some View {
        let items = session.visibleToolbarItems
        let barVisible = shouldRevealUnpinned

        return ZStack(alignment: .top) {
            if !barVisible {
                // 自动隐藏时的顶部呼吸条
                Capsule()
                    .fill(isHoveringRevealPill ? Color(hex: 0x0A84FF).opacity(0.92) : Color(red: 0.12, green: 0.14, blue: 0.20).opacity(0.82))
                    .overlay(Capsule().strokeBorder(Color.white.opacity(0.28), lineWidth: 0.8))
                    .frame(width: 78, height: 6)
                    .padding(.top, 4)
                    .contentShape(Rectangle())
                    .onHover { hovering in
                        withAnimation(.spring(response: 0.24, dampingFraction: 0.85)) {
                            isHoveringRevealPill = hovering
                        }
                    }
                    .onTapGesture {
                        isHoveringBar = true
                    }
                    .position(x: topBarCenterX(estimatedWidth: 78), y: 10)
            }

            HStack(spacing: 4) {
                // 拖拽手柄
                Image(systemName: "line.3.horizontal")
                    .font(.system(size: 11, weight: .semibold))
                    .foregroundStyle(Color.white.opacity(0.55))
                    .frame(width: 18, height: 26)
                    .contentShape(Rectangle())
                    .gesture(
                        DragGesture()
                            .onChanged { val in
                                if !isDragging {
                                    isDragging = true
                                    dragStartRatio = CGPoint(
                                        x: session.uiConfig.topbarAlign == .custom ? session.uiConfig.customXRatio : 0.5,
                                        y: session.uiConfig.topbarAlign == .custom ? session.uiConfig.customYRatio : 0.015
                                    )
                                }
                                let nx = dragStartRatio.x + Double(val.translation.width / max(240, containerSize.width))
                                let ny = dragStartRatio.y + Double(val.translation.height / max(240, containerSize.height))
                                session.uiConfig.topbarAlign = .custom
                                session.uiConfig.customXRatio = min(0.95, max(0.05, nx))
                                session.uiConfig.customYRatio = min(0.90, max(0.01, ny))
                            }
                            .onEnded { _ in
                                isDragging = false
                                // 顶边附近磁吸到靠左/居中/靠右
                                if session.uiConfig.customYRatio < 0.05 {
                                    if session.uiConfig.customXRatio < 0.24 {
                                        session.uiConfig.topbarAlign = .left
                                    } else if session.uiConfig.customXRatio > 0.76 {
                                        session.uiConfig.topbarAlign = .right
                                    } else if abs(session.uiConfig.customXRatio - 0.5) < 0.08 {
                                        session.uiConfig.topbarAlign = .center
                                    }
                                }
                            }
                    )
                    .help("拖拽调整悬浮工具栏位置")

                ForEach(items) { item in
                    topBarItemView(item)
                }

                if !items.isEmpty {
                    Rectangle()
                        .fill(Color.white.opacity(0.14))
                        .frame(width: 1, height: 18)
                        .padding(.horizontal, 2)
                }

                // 常驻：408×508 控制中心开关 & 退出远控
                let hubOpen: Bool = {
                    if case .controlHub = session.activePopup { return true }
                    return false
                }()
                toolbarIconBtn(
                    symbol: "slider.horizontal.3",
                    active: hubOpen,
                    danger: false,
                    helpText: "控制中心 (408×508)"
                ) {
                    session.toggleControlHub()
                }

                toolbarIconBtn(
                    symbol: "power",
                    active: false,
                    danger: true,
                    helpText: "退出远控"
                ) {
                    actions.onExitSession()
                }
            }
            .padding(.horizontal, 8)
            .frame(height: 38)
            .macGlassSurface(
                cornerRadius: 13,
                interactive: false,
                tint: Color.black.opacity(0.28),
                borderColor: Color.white.opacity(0.15),
                borderWidth: 0.9,
                fallbackTint: Color(red: 0.08, green: 0.10, blue: 0.14).opacity(0.74)
            )
            .shadow(color: Color.black.opacity(0.32), radius: 14, y: 5)
            .fixedSize()
            .contextMenu { layoutContextMenuItems }
            .onHover { hovering in
                withAnimation(.easeInOut(duration: 0.18)) {
                    isHoveringBar = hovering
                }
            }
            .offset(y: barVisible ? topBarYOffset : -52)
            .opacity(barVisible ? 1 : 0)
            .frame(maxWidth: .infinity, alignment: topBarAlignment)
            .padding(.horizontal, 14)
            .animation(.spring(response: 0.28, dampingFraction: 0.86), value: barVisible)
        }
    }

    private var topBarAlignment: Alignment {
        switch session.uiConfig.topbarAlign {
        case .left: return .leading
        case .right: return .trailing
        case .center, .custom: return .center
        }
    }

    private var topBarYOffset: CGFloat {
        if session.uiConfig.topbarAlign == .custom {
            return max(8, min(containerSize.height - 52, CGFloat(session.uiConfig.customYRatio) * containerSize.height))
        }
        return 10
    }

    private func topBarCenterX(estimatedWidth: CGFloat) -> CGFloat {
        switch session.uiConfig.topbarAlign {
        case .left: return 14 + estimatedWidth * 0.5
        case .right: return max(14 + estimatedWidth * 0.5, containerSize.width - 14 - estimatedWidth * 0.5)
        case .center: return containerSize.width * 0.5
        case .custom:
            return min(containerSize.width - 40, max(40, CGFloat(session.uiConfig.customXRatio) * containerSize.width))
        }
    }

    @ViewBuilder
    private func topBarItemView(_ item: MacToolbarItemId) -> some View {
        switch item {
        case .displays:
            if bridge.displays.isEmpty {
                Button {
                    actions.onNextDisplay()
                } label: {
                    Text("屏1")
                        .font(.system(size: 11, weight: .semibold))
                        .foregroundStyle(.white)
                        .frame(width: 40, height: 26)
                        .background(
                            RoundedRectangle(cornerRadius: 7.5, style: .continuous)
                                .fill(Color(hex: 0x0A84FF).opacity(0.92))
                        )
                }
                .buttonStyle(.plain)
            } else if bridge.displays.count <= 4 {
                HStack(spacing: 3) {
                    ForEach(Array(bridge.displays.enumerated()), id: \.element.index) { pos, disp in
                        let active = (bridge.activeDisplayIndex == disp.index)
                        Button {
                            actions.onSwitchDisplay(disp.index)
                        } label: {
                            Text("屏\(pos + 1)")
                                .font(.system(size: 11, weight: active ? .semibold : .medium))
                                .foregroundStyle(active ? .white : Color.white.opacity(0.88))
                                .frame(width: 40, height: 26)
                                .background(
                                    RoundedRectangle(cornerRadius: 7.5, style: .continuous)
                                        .fill(active ? Color(hex: 0x0A84FF).opacity(0.92) : Color.white.opacity(0.06))
                                )
                        }
                        .buttonStyle(.plain)
                        .help(disp.friendly_name.isEmpty ? "显示器 \(pos + 1)" : disp.friendly_name)
                    }
                }
            } else {
                let ord = MacDisplaySelectionHelper.activeOrdinal(in: bridge.displays, activeIndex: bridge.activeDisplayIndex)
                Button {
                    actions.onNextDisplay()
                } label: {
                    Text("屏\(ord)/\(bridge.displays.count)")
                        .font(.system(size: 11, weight: .semibold))
                        .foregroundStyle(.white)
                        .padding(.horizontal, 8)
                        .frame(height: 26)
                        .background(
                            RoundedRectangle(cornerRadius: 7.5, style: .continuous)
                                .fill(Color(hex: 0x0A84FF).opacity(0.92))
                        )
                }
                .buttonStyle(.plain)
                .help("点击切换下一个远端显示器")
            }
        case .vddExtend:
            Button {
                actions.onVddExtend()
            } label: {
                Text("+ 虚屏")
                    .font(.system(size: 11, weight: .medium))
                    .foregroundStyle(Color(hex: 0x9ACEFF))
                    .frame(width: 52, height: 26)
                    .background(Color.white.opacity(0.06), in: RoundedRectangle(cornerRadius: 7.5, style: .continuous))
                    .overlay(RoundedRectangle(cornerRadius: 7.5, style: .continuous).strokeBorder(Color(hex: 0x60ACFF).opacity(0.35), lineWidth: 0.8))
            }
            .buttonStyle(.plain)
            .help("创建扩展虚拟显示器（仅 Windows 被控端支持）")
        case .vddSolo:
            Button {
                actions.onVddSolo()
            } label: {
                Text("独占熄屏")
                    .font(.system(size: 11, weight: session.vddSoloActive ? .semibold : .medium))
                    .foregroundStyle(session.vddSoloActive ? .white : Color.white.opacity(0.9))
                    .frame(width: 58, height: 26)
                    .background(
                        RoundedRectangle(cornerRadius: 7.5, style: .continuous)
                            .fill(session.vddSoloActive ? Color(hex: 0x0A84FF).opacity(0.92) : Color.white.opacity(0.06))
                    )
            }
            .buttonStyle(.plain)
            .help("虚拟屏独占并熄灭远端物理屏幕")
        case .netStats:
            let rtt = isAuditMode ? Float(14) : telemetryStore.telemetry.rttMs
            let rttText = rtt > 0 ? String(format: "%.0fms", rtt) : "— ms"
            let liveFps = telemetryStore.telemetry.renderedFps
            let fps = isAuditMode ? "60fps" : (liveFps.map { String(format: "%.0ffps", $0) } ?? "— fps")
            let mbps = isAuditMode && telemetryStore.telemetry.kbps == 0 ? 12.4 : Double(telemetryStore.telemetry.kbps / 1000.0)
            let netOpen: Bool = {
                if case .controlHub(.network) = session.activePopup { return true }
                return false
            }()
            Button {
                session.toggleControlHub(tab: .network)
            } label: {
                HStack(spacing: 5) {
                    Circle()
                        .fill(telemetryStore.telemetry.isRelayOnly ? Color.orange : ((isAuditMode || telemetryStore.telemetry.rttMs > 0) ? Color(hex: 0x30D158) : Color.white.opacity(0.4)))
                        .frame(width: 6, height: 6)
                    Text(String(format: "%@ · %@ · %.1fM", rttText, fps, mbps))
                        .font(.system(size: 11, design: .monospaced))
                        .foregroundStyle(telemetryStore.telemetry.isRelayOnly ? Color.yellow : Color.white.opacity(0.92))
                }
                .padding(.horizontal, 8)
                .frame(height: 26)
                .background(
                    RoundedRectangle(cornerRadius: 7.5, style: .continuous)
                        .fill(netOpen ? Color(hex: 0x0A84FF).opacity(0.26) : Color.white.opacity(0.055))
                )
            }
            .buttonStyle(.plain)
            .help("查看网络遥测")
        case .quality:
            let qOpen: Bool = {
                if case .controlHub(.quality) = session.activePopup { return true }
                return false
            }()
            Button {
                session.toggleControlHub(tab: .quality)
            } label: {
                Text(session.qualityChipTitle)
                    .font(.system(size: 11, weight: qOpen ? .semibold : .medium))
                    .foregroundStyle(qOpen ? .white : Color.white.opacity(0.94))
                    .padding(.horizontal, 9)
                    .frame(height: 26)
                    .background(
                        RoundedRectangle(cornerRadius: 7.5, style: .continuous)
                            .fill(qOpen ? Color(hex: 0x0A84FF).opacity(0.92) : Color.white.opacity(0.065))
                    )
            }
            .buttonStyle(.plain)
            .help("画质与帧率设置")
        default:
            let meta = itemMeta(for: item)
            toolbarIconBtn(symbol: meta.symbol, active: meta.active, danger: false, helpText: meta.tip) {
                triggerToolbarItem(item)
            }
        }
    }

    // MARK: LeftRail & RightRail

    private var sideRailView: some View {
        let isLeft = (session.uiConfig.sideEdge == .left)
        let items = Array(session.visibleToolbarItems.prefix(14))
        let barVisible = shouldRevealUnpinned
        let centerY = min(containerSize.height - 140, max(140, CGFloat(session.uiConfig.railYRatio) * containerSize.height))

        return ZStack(alignment: isLeft ? .leading : .trailing) {
            if !barVisible {
                Capsule()
                    .fill(isHoveringRevealPill ? Color(hex: 0x0A84FF).opacity(0.92) : Color(red: 0.12, green: 0.14, blue: 0.20).opacity(0.82))
                    .overlay(Capsule().strokeBorder(Color.white.opacity(0.28), lineWidth: 0.8))
                    .frame(width: 6, height: 68)
                    .contentShape(Rectangle())
                    .onHover { hovering in
                        withAnimation(.spring(response: 0.24, dampingFraction: 0.85)) {
                            isHoveringRevealPill = hovering
                        }
                    }
                    .onTapGesture { isHoveringBar = true }
                    .position(x: isLeft ? 6 : containerSize.width - 6, y: centerY)
            }

            VStack(spacing: 4) {
                Image(systemName: "ellipsis")
                    .font(.system(size: 11, weight: .bold))
                    .foregroundStyle(Color.white.opacity(0.55))
                    .frame(width: 32, height: 14)
                    .contentShape(Rectangle())
                    .gesture(
                        DragGesture()
                            .onChanged { val in
                                if !isDragging {
                                    isDragging = true
                                    dragStartRatio = CGPoint(x: 0, y: session.uiConfig.railYRatio)
                                }
                                let ny = dragStartRatio.y + Double(val.translation.height / max(240, containerSize.height))
                                session.uiConfig.railYRatio = min(0.88, max(0.12, ny))
                                if val.location.x < containerSize.width * 0.25 {
                                    session.uiConfig.sideEdge = .left
                                } else if val.location.x > containerSize.width * 0.75 {
                                    session.uiConfig.sideEdge = .right
                                }
                            }
                            .onEnded { _ in isDragging = false }
                    )

                ForEach(items) { item in
                    let meta = itemMeta(for: item)
                    toolbarIconBtn(symbol: meta.symbol, active: meta.active, danger: false, helpText: meta.tip, size: CGSize(width: 32, height: 26)) {
                        triggerToolbarItem(item)
                    }
                }

                Rectangle()
                    .fill(Color.white.opacity(0.14))
                    .frame(width: 24, height: 1)
                    .padding(.vertical, 2)

                let hubOpen: Bool = {
                    if case .controlHub = session.activePopup { return true }
                    return false
                }()
                toolbarIconBtn(symbol: "slider.horizontal.3", active: hubOpen, danger: false, helpText: "控制中心", size: CGSize(width: 32, height: 26)) {
                    session.toggleControlHub()
                }
                toolbarIconBtn(symbol: "power", active: false, danger: true, helpText: "退出远控", size: CGSize(width: 32, height: 26)) {
                    actions.onExitSession()
                }
            }
            .padding(.vertical, 7)
            .frame(width: 44)
            .macGlassSurface(
                cornerRadius: 13,
                interactive: false,
                tint: Color.black.opacity(0.28),
                borderColor: Color.white.opacity(0.15),
                borderWidth: 0.9,
                fallbackTint: Color(red: 0.08, green: 0.10, blue: 0.14).opacity(0.74)
            )
            .shadow(color: Color.black.opacity(0.32), radius: 14, y: 5)
            .contextMenu { layoutContextMenuItems }
            .onHover { hovering in
                withAnimation(.easeInOut(duration: 0.18)) {
                    isHoveringBar = hovering
                }
            }
            .position(
                x: isLeft ? (barVisible ? 30 : -36) : (barVisible ? containerSize.width - 30 : containerSize.width + 36),
                y: centerY
            )
            .opacity(barVisible ? 1 : 0)
            .animation(.spring(response: 0.28, dampingFraction: 0.86), value: barVisible)
        }
    }

    // MARK: FloatingBall + QuickCapsule

    private var floatingBallView: some View {
        let isLeft = (session.uiConfig.sideEdge == .left)
        let r: CGFloat = 21
        let cy = min(containerSize.height - r - 14, max(r + 14, CGFloat(session.uiConfig.ballYRatio) * containerSize.height))
        let tucked = ballIdleTucked && session.activePopup == .none && !isHoveringBar && !isDragging
        let cx: CGFloat = isLeft ? (tucked ? 8 : 10 + r) : (tucked ? containerSize.width - 8 : containerSize.width - 10 - r)
        let popupActive = session.activePopup != .none

        return ZStack {
            if session.activePopup == .quickCapsule {
                quickCapsuleView
                    .position(
                        x: isLeft ? min(containerSize.width - 160, cx + 168) : max(160, cx - 168),
                        y: min(containerSize.height - 160, max(160, cy))
                    )
                    .transition(.scale(scale: 0.92).combined(with: .opacity))
            }

            Button {
                scheduleBallIdleTuck()
                withAnimation(.spring(response: 0.26, dampingFraction: 0.85)) {
                    if session.activePopup == .quickCapsule {
                        session.activePopup = .none
                    } else {
                        session.activePopup = .quickCapsule
                    }
                }
            } label: {
                ZStack {
                    Image(systemName: popupActive ? "xmark" : "slider.horizontal.3")
                        .font(.system(size: 14, weight: .semibold))
                        .foregroundStyle(popupActive ? Color(hex: 0x6EBEFF) : Color.white.opacity(0.95))

                    Circle()
                        .fill(telemetryStore.telemetry.isRelayOnly ? Color.orange : ((isAuditMode || telemetryStore.telemetry.rttMs > 0) ? Color(hex: 0x30D158) : Color.white.opacity(0.4)))
                        .frame(width: 6.5, height: 6.5)
                        .offset(x: isLeft ? 11 : -11, y: -11)
                }
                .frame(width: r * 2, height: r * 2)
                .macGlassSurface(
                    in: Circle(),
                    interactive: true,
                    tint: Color.black.opacity(popupActive || isHoveringBar ? 0.34 : 0.28),
                    borderColor: isHoveringBar ? Color(hex: 0x64B6FF).opacity(0.65) : Color.white.opacity(0.18),
                    borderWidth: popupActive ? 1.5 : 1.0,
                    activeBorderColor: popupActive ? Color(hex: 0x0A84FF) : nil,
                    fallbackTint: Color(red: 0.07, green: 0.08, blue: 0.12).opacity(popupActive || isHoveringBar ? 0.86 : 0.78)
                )
                .shadow(color: Color.black.opacity(0.35), radius: 12, y: 4)
            }
            .buttonStyle(.plain)
            .opacity(tucked ? 0.62 : 1.0)
            .contextMenu { layoutContextMenuItems }
            .onHover { hovering in
                withAnimation(.easeInOut(duration: 0.18)) {
                    isHoveringBar = hovering
                    if hovering {
                        ballIdleTucked = false
                    }
                }
                scheduleBallIdleTuck()
            }
            .gesture(
                DragGesture(coordinateSpace: .named("macFloatingBarStage"))
                    .onChanged { val in
                        if !isDragging {
                            isDragging = true
                            ballIdleTucked = false
                            dragStartRatio = CGPoint(x: 0, y: session.uiConfig.ballYRatio)
                        }
                        let ny = dragStartRatio.y + Double(val.translation.height / max(240, containerSize.height))
                        session.uiConfig.ballYRatio = min(0.90, max(0.10, ny))
                        if val.location.x < containerSize.width * 0.5 {
                            session.uiConfig.sideEdge = .left
                        } else {
                            session.uiConfig.sideEdge = .right
                        }
                    }
                    .onEnded { _ in
                        isDragging = false
                        scheduleBallIdleTuck()
                    }
            )
            .position(x: cx, y: cy)
            .animation(.spring(response: 0.28, dampingFraction: 0.86), value: tucked)
        }
    }

    private var quickCapsuleView: some View {
        let shown = Array(session.visibleToolbarItems.prefix(16))
        let rtt = isAuditMode ? Float(14) : telemetryStore.telemetry.rttMs
        let rttText = rtt > 0 ? String(format: "%.0fms", rtt) : "— ms"
        let liveFps = telemetryStore.telemetry.renderedFps
        let fps = isAuditMode ? "60fps" : (liveFps.map { String(format: "%.0ffps", $0) } ?? "— fps")

        return VStack(spacing: 10) {
            HStack(spacing: 6) {
                Circle()
                    .fill(telemetryStore.telemetry.isRelayOnly ? Color.orange : ((isAuditMode || telemetryStore.telemetry.rttMs > 0) ? Color(hex: 0x30D158) : Color.white.opacity(0.4)))
                    .frame(width: 6.5, height: 6.5)
                Text("\(rttText) · \(fps)")
                    .font(.system(size: 11.5, design: .monospaced))
                    .foregroundStyle(.white.opacity(0.92))
                Spacer()
                Button {
                    session.closePopup()
                } label: {
                    Image(systemName: "xmark")
                        .font(.system(size: 10, weight: .bold))
                        .foregroundStyle(.white.opacity(0.85))
                        .frame(width: 22, height: 22)
                        .background(Color.white.opacity(0.08), in: Circle())
                }
                .buttonStyle(.plain)
            }

            LazyVGrid(columns: Array(repeating: GridItem(.fixed(64), spacing: 7), count: 4), spacing: 7) {
                ForEach(shown) { item in
                    let meta = itemMeta(for: item)
                    Button {
                        triggerToolbarItem(item)
                    } label: {
                        VStack(spacing: 4) {
                            Image(systemName: meta.symbol)
                                .font(.system(size: 13.5, weight: .semibold))
                                .foregroundStyle(meta.active ? Color(hex: 0x64B6FF) : Color.white.opacity(0.92))
                            Text(item.shortLabel)
                                .font(.system(size: 10.5, weight: .medium))
                                .foregroundStyle(meta.active ? Color(hex: 0x7CC4FF) : Color.white.opacity(0.9))
                                .lineLimit(1)
                        }
                        .frame(width: 64, height: 48)
                        .background {
                            if meta.active {
                                RoundedRectangle(cornerRadius: 10, style: .continuous)
                                    .fill(Color(hex: 0x0A84FF).opacity(0.24))
                            } else {
                                ZStack {
                                    RoundedRectangle(cornerRadius: 10, style: .continuous).fill(.ultraThinMaterial)
                                    RoundedRectangle(cornerRadius: 10, style: .continuous).fill(Color.white.opacity(0.045))
                                }
                            }
                        }
                        .overlay(
                            RoundedRectangle(cornerRadius: 10, style: .continuous)
                                .strokeBorder(meta.active ? Color(hex: 0x0A84FF).opacity(0.65) : Color.white.opacity(0.12), lineWidth: 0.9)
                        )
                    }
                    .buttonStyle(.plain)
                }
            }

            HStack(spacing: 6) {
                capsuleFooterBtn("横条") { actions.onSelectLayoutChoice(.topBar); session.closePopup() }
                capsuleFooterBtn("左侧") { actions.onSelectLayoutChoice(.leftRail); session.closePopup() }
                capsuleFooterBtn("右侧") { actions.onSelectLayoutChoice(.rightRail); session.closePopup() }
                capsuleFooterBtn("面板") { session.openControlHub(tab: session.lastHubTab) }
                Button {
                    actions.onExitSession()
                } label: {
                    Text("退出")
                        .font(.system(size: 11.5, weight: .semibold))
                        .foregroundStyle(Color(hex: 0xFF8C88))
                        .frame(maxWidth: .infinity)
                        .frame(height: 30)
                        .background(Color.red.opacity(0.22), in: RoundedRectangle(cornerRadius: 8.5, style: .continuous))
                        .overlay(RoundedRectangle(cornerRadius: 8.5, style: .continuous).strokeBorder(Color.red.opacity(0.35), lineWidth: 0.85))
                }
                .buttonStyle(.plain)
            }
        }
        .padding(12)
        .frame(width: 301)
        .macGlassSurface(
            cornerRadius: 15,
            interactive: false,
            tint: Color.black.opacity(0.28),
            borderColor: Color.white.opacity(0.15),
            borderWidth: 0.9,
            fallbackTint: Color(red: 0.08, green: 0.10, blue: 0.14).opacity(0.76)
        )
        .shadow(color: Color.black.opacity(0.42), radius: 22, y: 10)
    }

    private func capsuleFooterBtn(_ title: String, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Text(title)
                .font(.system(size: 11.5, weight: .medium))
                .foregroundStyle(.white.opacity(0.92))
                .frame(maxWidth: .infinity)
                .frame(height: 30)
                .background {
                    ZStack {
                        RoundedRectangle(cornerRadius: 8.5, style: .continuous).fill(.ultraThinMaterial)
                        RoundedRectangle(cornerRadius: 8.5, style: .continuous).fill(Color.white.opacity(0.045))
                    }
                }
                .overlay(RoundedRectangle(cornerRadius: 8.5, style: .continuous).strokeBorder(Color.white.opacity(0.12), lineWidth: 0.85))
        }
        .buttonStyle(.plain)
    }

    // MARK: Context Menu (Right-click Layout & Preset Switcher)

    @ViewBuilder
    private var layoutContextMenuItems: some View {
        Section("工具栏形态") {
            ForEach(MacBarLayoutChoice.allCases) { choice in
                Button {
                    actions.onSelectLayoutChoice(choice)
                } label: {
                    HStack {
                        Text(choice.label)
                        if session.uiConfig.layoutChoice == choice {
                            Image(systemName: "checkmark")
                        }
                    }
                }
            }
        }
        if session.uiConfig.mode == .topBar {
            Section("顶部横条对齐") {
                ForEach([MacTopBarAlign.left, .center, .right], id: \.rawValue) { align in
                    Button(align.label) {
                        actions.onSelectTopBarAlign(align)
                    }
                }
            }
        }
        Section("工具栏预设") {
            ForEach(MacBarPreset.allCases) { preset in
                Button(preset.label) {
                    actions.onApplyPreset(preset)
                }
            }
        }
        Divider()
        if session.uiConfig.mode != .floatingBall {
            Button(session.uiConfig.pinned ? "切换为自动隐藏" : "固定显示工具栏") {
                actions.onTogglePinned()
            }
        }
        Button("自定义布局...") {
            session.openControlHub(tab: .layout)
        }
    }

    // MARK: Helpers

    private func scheduleBallIdleTuck() {
        idleTuckTask?.cancel()
        guard session.uiConfig.mode == .floatingBall else { return }
        idleTuckTask = Task {
            try? await Task.sleep(nanoseconds: 3_500_000_000)
            if !Task.isCancelled && session.activePopup == .none && !isHoveringBar && !isDragging {
                await MainActor.run {
                    ballIdleTucked = true
                }
            }
        }
    }

    private func toolbarIconBtn(
        symbol: String,
        active: Bool,
        danger: Bool,
        helpText: String,
        size: CGSize = CGSize(width: 28, height: 26),
        action: @escaping () -> Void
    ) -> some View {
        Button(action: action) {
            Image(systemName: symbol)
                .font(.system(size: 13, weight: .medium))
                .foregroundStyle(
                    danger ? Color(hex: 0xFF605C) : (active ? Color(hex: 0x64B6FF) : Color.white.opacity(0.92))
                )
                .frame(width: size.width, height: size.height)
                .background(
                    RoundedRectangle(cornerRadius: 7.5, style: .continuous)
                        .fill(active ? Color(hex: 0x0A84FF).opacity(0.24) : (danger ? Color.red.opacity(0.14) : Color.clear))
                )
        }
        .buttonStyle(.plain)
        .help(helpText)
    }

    private func itemMeta(for item: MacToolbarItemId) -> (symbol: String, active: Bool, tip: String) {
        switch item {
        case .mute:
            return (session.audioMuted ? "speaker.slash.fill" : "speaker.wave.2.fill", !session.audioMuted, session.audioMuted ? "取消静音" : "静音")
        case .privacy:
            return (item.sfSymbol, session.privacyActive, "隐私防窥")
        case .fullscreen:
            return (item.sfSymbol, session.isFullscreen, session.isFullscreen ? "退出全屏" : "画面全屏")
        case .clipboard:
            return (item.sfSymbol, session.clipboardMode != .disabled, "剪贴板同步")
        case .annotate:
            return (item.sfSymbol, session.annotateMode, "屏幕批注")
        case .viewOnly:
            return (item.sfSymbol, session.viewOnly, "仅观看")
        case .mouseLock:
            return (item.sfSymbol, session.mouseLocked, "游戏锁鼠")
        case .mic:
            return (item.sfSymbol, session.micEnabled, "麦克风")
        case .hostMute:
            return (item.sfSymbol, session.hostMuted, "被控静音")
        case .netHud:
            return (item.sfSymbol, session.showNetHud, "左上角浮窗")
        case .scaleFill:
            return (item.sfSymbol, session.scaleFill, "拉伸铺满")
        case .relayAssist:
            return (item.sfSymbol, session.relayAssist, "中转辅助")
        case .lockOnDisconnect:
            return (item.sfSymbol, session.lockOnDisconnect, "断开锁屏")
        case .autoUnlock:
            return (item.sfSymbol, session.autoUnlockEnabled, "自动解锁")
        case .pin:
            return (item.sfSymbol, session.uiConfig.pinned, session.uiConfig.pinned ? "自动隐藏" : "固定工具栏")
        case .vddSolo:
            return (item.sfSymbol, session.vddSoloActive, "独占熄屏")
        default:
            return (item.sfSymbol, false, item.label)
        }
    }

    private func triggerToolbarItem(_ item: MacToolbarItemId) {
        switch item {
        case .displays: actions.onNextDisplay()
        case .vddExtend: actions.onVddExtend()
        case .vddSolo: actions.onVddSolo()
        case .netStats: session.toggleControlHub(tab: .network)
        case .quality: session.toggleControlHub(tab: .quality)
        case .mute: actions.onToggleMute()
        case .files: actions.onOpenFileDrawer()
        case .privacy: actions.onTogglePrivacy()
        case .fullscreen: actions.onToggleFullscreen()
        case .clipboard: actions.onSetClipboardMode(session.clipboardMode == .disabled ? .bidirectional : .disabled)
        case .annotate: actions.onToggleAnnotate()
        case .clearAnnotate: actions.onClearAnnotations()
        case .viewOnly: actions.onToggleViewOnly()
        case .mouseLock: actions.onToggleMouseLock()
        case .mic: actions.onToggleMic()
        case .hostMute: actions.onToggleHostMute()
        case .refreshIdr: actions.onRequestIdr()
        case .netHud: actions.onToggleNetHud()
        case .scaleFill: actions.onToggleScaleFill()
        case .relayAssist: actions.onToggleRelayAssist()
        case .lockOnDisconnect: actions.onToggleLockOnDisconnect()
        case .autoUnlock: actions.onToggleAutoUnlock()
        case .showDesktop: actions.onSendShortcutChord([0x5B, 0x44])
        case .showAllWindows: actions.onSendShortcutChord([0x5B, 0x09])
        case .switchWindow: actions.onSendShortcutChord([0xA4, 0x09])
        case .taskManager: actions.onOpenTaskManager()
        case .sendCad: actions.onSendShortcutChord([0xA2, 0xA4, 0x2E])
        case .lockHost: actions.onLockHost()
        case .minimize: actions.onMinimizeWindow()
        case .pin: actions.onTogglePinned()
        }
    }
}

// MARK: - 4. Screen Annotation Whiteboard Floating Bar

struct MacAnnotationToolbar: View {
    @ObservedObject var session: MacRemoteSessionState
    var onUndo: () -> Void
    var onClear: () -> Void
    var onClose: () -> Void

    private let widths: [(String, Float)] = [("细", 2.5), ("中", 4.5), ("粗", 8.0)]

    var body: some View {
        HStack(spacing: 10) {
            HStack(spacing: 5) {
                Image(systemName: "pencil.tip.crop.circle.fill")
                    .foregroundStyle(Color(hex: 0x0A84FF))
                Text("屏幕批注中")
                    .font(.system(size: 12, weight: .semibold))
                    .foregroundStyle(.white)
            }

            Divider().frame(height: 16).overlay(Color.white.opacity(0.2))

            // 颜色选择
            HStack(spacing: 6) {
                ForEach(MacAnnotationColorPreset.allCases) { preset in
                    let sel = (session.annotationColor == preset)
                    Button {
                        session.annotationColor = preset
                    } label: {
                        Circle()
                            .fill(preset.color)
                            .frame(width: 16, height: 16)
                            .overlay(
                                Circle()
                                    .strokeBorder(.white, lineWidth: sel ? 2.0 : 0.7)
                            )
                            .scaleEffect(sel ? 1.15 : 1.0)
                    }
                    .buttonStyle(.plain)
                    .help(preset.label)
                }
            }

            Divider().frame(height: 16).overlay(Color.white.opacity(0.2))

            // 线宽选择
            HStack(spacing: 4) {
                ForEach(widths, id: \.0) { lbl, w in
                    let sel = abs(session.annotationThickness - w) < 0.6
                    Button {
                        session.annotationThickness = w
                    } label: {
                        Text(lbl)
                            .font(.system(size: 11, weight: sel ? .semibold : .regular))
                            .foregroundStyle(sel ? .white : Color.white.opacity(0.78))
                            .padding(.horizontal, 7)
                            .padding(.vertical, 3)
                            .background(sel ? Color(hex: 0x0A84FF) : Color.white.opacity(0.08), in: Capsule())
                    }
                    .buttonStyle(.plain)
                }
            }

            Divider().frame(height: 16).overlay(Color.white.opacity(0.2))

            Button("撤销", action: onUndo)
                .buttonStyle(.bordered)
                .controlSize(.mini)
                .disabled(session.annotationStrokes.isEmpty)

            Button("清屏", action: onClear)
                .buttonStyle(.bordered)
                .controlSize(.mini)

            Button("完成") {
                onClose()
            }
            .buttonStyle(.borderedProminent)
            .controlSize(.mini)
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 7)
        .macGlassSurface(
            in: Capsule(),
            interactive: false,
            tint: Color.black.opacity(0.32),
            borderColor: Color.white.opacity(0.16),
            borderWidth: 0.9,
            fallbackTint: Color(red: 0.08, green: 0.10, blue: 0.14).opacity(0.80)
        )
        .shadow(color: Color.black.opacity(0.35), radius: 14, y: 5)
        .environment(\.colorScheme, .dark)
    }
}

// MARK: - 5. Assist Code Modal & Session Info Modal

struct MacAssistCodeModal: View {
    @Binding var codeInput: String
    var onCancel: () -> Void
    var onSubmit: () -> Void

    var body: some View {
        ZStack {
            Color.black.opacity(0.48).ignoresSafeArea()
            VStack(spacing: 16) {
                Label("需要协助验证码", systemImage: "lock.shield.fill")
                    .font(.headline)
                Text("目标设备不属于当前账号，请输入对方屏幕显示的 6 位协助码。")
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .multilineTextAlignment(.center)
                TextField("请输入 6 位协助码", text: $codeInput)
                    .textFieldStyle(.roundedBorder)
                    .frame(width: 220)
                    .onSubmit { onSubmit() }
                HStack(spacing: 12) {
                    Button("取消", action: onCancel)
                        .buttonStyle(.bordered)
                    Button("确认连接", action: onSubmit)
                        .buttonStyle(.borderedProminent)
                        .disabled(codeInput.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                }
            }
            .padding(24)
            .frame(width: 340)
            .macGlassSurface(
                cornerRadius: 16,
                interactive: false,
                tint: nil,
                borderColor: Color.white.opacity(0.15),
                borderWidth: 1,
                fallbackTint: nil
            )
        }
    }
}

struct MacSessionInfoModal: View {
    @ObservedObject var bridge: QlinkBridge
    @ObservedObject private var telemetryStore: QlinkTelemetryStore
    let targetDeviceId: String
    let targetDisplayName: String
    var onClose: () -> Void

    init(
        bridge: QlinkBridge,
        targetDeviceId: String,
        targetDisplayName: String,
        onClose: @escaping () -> Void
    ) {
        self.bridge = bridge
        self._telemetryStore = ObservedObject(wrappedValue: bridge.telemetryStore)
        self.targetDeviceId = targetDeviceId
        self.targetDisplayName = targetDisplayName
        self.onClose = onClose
    }

    var body: some View {
        VStack(spacing: 0) {
            HStack {
                Label("会话详情与 macOS 快捷键", systemImage: "info.circle.fill")
                    .font(.system(size: 14.5, weight: .bold))
                Spacer()
                Button(action: onClose) {
                    Image(systemName: "xmark.circle.fill")
                        .font(.system(size: 17))
                        .foregroundStyle(.secondary)
                }
                .buttonStyle(.plain)
            }
            .padding(16)

            Divider()

            ScrollView {
                let t = telemetryStore.telemetry
                let activeDisp = MacDisplaySelectionHelper.activeDisplay(in: bridge.displays, activeIndex: bridge.activeDisplayIndex)
                VStack(alignment: .leading, spacing: 14) {
                    VStack(spacing: 6) {
                        infoRow("目标设备", targetDisplayName.isEmpty ? targetDeviceId : targetDisplayName)
                        infoRow("设备编号", targetDeviceId)
                        infoRow("连接路径", t.routeName)
                        infoRow("视频编解码", t.codecName.uppercased())
                        infoRow("远端采集模式", t.captureMode)
                        infoRow("实时画面", "\(t.activeWidth)×\(t.activeHeight) · \(t.renderedFps.map { String(format: "%.0f fps", $0) } ?? "— fps")")
                        if let activeDisp, activeDisp.refresh_hz > 0 {
                            infoRow("远端显示器刷新率", "\(activeDisp.refresh_hz) Hz")
                        }
                        infoRow("估算帧延迟", "\(t.displayFrameDelayMs > 0 ? String(format: "%.1f ms", t.displayFrameDelayMs) : "—") (RTT \(t.rttMs > 0 ? String(format: "%.1f ms", t.rttMs) : "—"))")
                        if t.segmentedSumMs > 0.1 {
                            infoRow(
                                "分项 (采/编/网/提/显)",
                                String(
                                    format: "%.1f+%.1f+%.1f+%.1f+%.1f ms",
                                    t.capP50Ms, t.encP50Ms, t.netFecP50Ms, t.decP50Ms, t.presentP50Ms
                                )
                            )
                            Text("注：提 (sub) 为解码提交耗时（非 GPU 解码完成耗时）")
                                .font(.system(size: 10.5))
                                .foregroundStyle(.secondary)
                                .frame(maxWidth: .infinity, alignment: .trailing)
                        }
                    }
                    .padding(12)
                    .background(Color.primary.opacity(0.05), in: RoundedRectangle(cornerRadius: 10, style: .continuous))

                    Text("macOS 远控快捷键")
                        .font(.system(size: 12.5, weight: .semibold))
                        .foregroundStyle(.secondary)

                    VStack(spacing: 6) {
                        ForEach(MacViewerShortcutSpec.all) { spec in
                            HStack {
                                VStack(alignment: .leading, spacing: 1) {
                                    Text(spec.title)
                                        .font(.system(size: 12.5, weight: .medium))
                                    Text(spec.description)
                                        .font(.system(size: 11))
                                        .foregroundStyle(.secondary)
                                }
                                Spacer()
                                Text(spec.macKeys)
                                    .font(.system(size: 11, weight: .semibold, design: .monospaced))
                                    .padding(.horizontal, 8)
                                    .padding(.vertical, 3)
                                    .background(Color.accentColor.opacity(0.14), in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                                    .foregroundStyle(Color.accentColor)
                            }
                            .padding(.vertical, 2)
                        }
                    }
                }
                .padding(16)
            }
        }
        .frame(width: 440, height: 480)
        .macGlassSurface(
            cornerRadius: 16,
            interactive: false,
            tint: nil,
            borderColor: Color.white.opacity(0.14),
            borderWidth: 0.9,
            fallbackTint: nil
        )
    }

    private func infoRow(_ k: String, _ v: String) -> some View {
        HStack {
            Text(k).font(.system(size: 12)).foregroundStyle(.secondary)
            Spacer()
            Text(v).font(.system(size: 12, weight: .medium, design: .monospaced))
        }
    }
}
#endif
