#if os(macOS)
import AppKit
import QlinkCore
import SwiftUI

/// 远控动作统一分发器（由 `MacRemoteWindowView` 实现并注入浮窗与 408×508 控制中心）。
@MainActor
struct MacRemoteActionHandler {
    var onExitSession: () -> Void
    var onMinimizeWindow: () -> Void
    var onToggleFullscreen: () -> Void
    var onToggleMute: () -> Void
    var onToggleMic: () -> Void
    var onToggleViewOnly: () -> Void
    var onToggleHostMute: () -> Void
    var onToggleRestoreMuteOnExit: () -> Void
    var onToggleLockOnDisconnect: () -> Void
    var onToggleAutoUnlock: () -> Void
    var onUnlockHostNow: () -> Void
    var onTogglePrivacy: () -> Void
    var onSelectPrivacyWallpaper: (String) -> Void
    var onSetClipboardMode: (MacClipboardSyncMode) -> Void
    var onToggleNetHud: () -> Void
    var onToggleMouseLock: () -> Void
    var onToggleAnnotate: () -> Void
    var onClearAnnotations: () -> Void
    var onToggleScaleFill: () -> Void
    var onSetScalePct: (UInt32) -> Void
    var onSetQualityTier: (MacQualityTier) -> Void
    var onSetFpsTier: (MacFpsTier) -> Void
    var onSetTrueColor444: (Bool) -> Void
    var onToggleRelayAssist: () -> Void
    var onRequestIdr: () -> Void
    var onSwitchDisplay: (UInt32) -> Void
    var onPrevDisplay: () -> Void
    var onNextDisplay: () -> Void
    var onSetResolution: (String) -> Void
    var onVddExtend: () -> Void
    var onVddSolo: () -> Void
    var onVddDestroyAll: () -> Void
    var onOpenFileDrawer: () -> Void
    var onOpenLocalDownloads: () -> Void
    var onOpenTerminalWindow: () -> Void
    var onOpenPortForwardModal: () -> Void
    var onOpenSessionInfo: () -> Void
    var onSendShortcutChord: ([UInt32]) -> Void
    var onOpenTaskManager: () -> Void
    var onLockHost: () -> Void
    var onLaunchRemoteApp: (String, String) -> Void
    var onRebootHost: () -> Void
    var onShutdownHost: () -> Void
    var onUpdateHost: () -> Void
    var onToggleAutoTest: () -> Void
    var onSelectLayoutChoice: (MacBarLayoutChoice) -> Void
    var onSelectTopBarAlign: (MacTopBarAlign) -> Void
    var onTogglePinned: () -> Void
    var onApplyPreset: (MacBarPreset) -> Void
    var onResetLayoutDefaults: () -> Void
}

// MARK: - 408×508 Liquid Glass 7-Tab Control Hub (`window_popups.rs` 1:1 Port)

struct MacViewerControlHub: View {
    @ObservedObject var bridge: QlinkBridge
    @ObservedObject private var telemetryStore: QlinkTelemetryStore
    @ObservedObject var session: MacRemoteSessionState
    let targetDeviceId: String
    let targetOsName: String
    let isAuditMode: Bool
    let actions: MacRemoteActionHandler

    @Namespace private var tabNamespace

    init(
        bridge: QlinkBridge,
        session: MacRemoteSessionState,
        targetDeviceId: String,
        targetOsName: String,
        isAuditMode: Bool,
        actions: MacRemoteActionHandler
    ) {
        self.bridge = bridge
        self._telemetryStore = ObservedObject(wrappedValue: bridge.telemetryStore)
        self.session = session
        self.targetDeviceId = targetDeviceId
        self.targetOsName = targetOsName
        self.isAuditMode = isAuditMode
        self.actions = actions
    }

    private var targetIsMacOS: Bool {
        let low = targetOsName.lowercased()
        return low.contains("mac") || low.contains("darwin")
    }

    private func sendCtrlAltDel() {
        guard !session.viewOnly else { return }
        bridge.sendHostCommand(action: 0, enabled: true, arg: "sys:cad")
        session.showFeedback("已发送 Ctrl+Alt+Del 安全组合键指令")
    }

    private var currentTab: MacHubTab {
        if case .controlHub(let t) = session.activePopup {
            return t
        }
        return session.lastHubTab
    }

    private var effectiveRtt: Float {
        isAuditMode && telemetryStore.telemetry.rttMs == 0 ? 14 : telemetryStore.telemetry.rttMs
    }

    private var effectiveFpsText: String {
        if isAuditMode { return "60fps" }
        return telemetryStore.telemetry.renderedFps.map { String(format: "%.0ffps", $0) } ?? "— fps"
    }

    private var effectiveRouteLabel: String {
        if bridge.isConnected && !telemetryStore.telemetry.routeName.isEmpty {
            return telemetryStore.telemetry.routeName
        }
        return isAuditMode ? "LAN 直连" : bridge.statusText
    }

    var body: some View {
        VStack(spacing: 0) {
            headerBar
                .frame(height: 26)
                .padding(.bottom, 10)

            segmentedTabBar
                .frame(height: 32)
                .padding(.bottom, 12)

            tabBodyContent
                .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .top)
        }
        .padding(14)
        .frame(width: 408, height: 508)
        .macGlassSurface(
            cornerRadius: 15,
            interactive: false,
            tint: Color.black.opacity(0.28),
            borderColor: Color.white.opacity(0.15),
            borderWidth: 1,
            fallbackTint: Color(red: 0.08, green: 0.10, blue: 0.14).opacity(0.72)
        )
        .shadow(color: Color.black.opacity(0.45), radius: 28, y: 12)
        .environment(\.colorScheme, .dark)
    }

    // MARK: - Header Strip (26 pt)

    private var headerBar: some View {
        HStack(spacing: 8) {
            Circle()
                .fill(telemetryStore.telemetry.isRelayOnly ? Color.orange : (effectiveRtt <= 0 ? Color.white.opacity(0.4) : (effectiveRtt < 80 ? Color(hex: 0x30D158) : Color.orange)))
                .frame(width: 7, height: 7)

            Text(effectiveRouteLabel)
                .font(.system(size: 13, weight: .semibold))
                .foregroundStyle(Color.white.opacity(0.96))
                .lineLimit(1)

            Spacer()

            Text("\(effectiveRtt > 0 ? String(format: "%.0fms", effectiveRtt) : "— ms") · \(effectiveFpsText)")
                .font(.system(size: 11.5, design: .monospaced))
                .foregroundStyle(Color.white.opacity(0.62))

            Button {
                session.closePopup()
            } label: {
                ZStack {
                    Circle()
                        .fill(Color.white.opacity(0.08))
                        .overlay(Circle().strokeBorder(Color.white.opacity(0.12), lineWidth: 0.8))
                        .frame(width: 24, height: 24)
                    Image(systemName: "xmark")
                        .font(.system(size: 10, weight: .bold))
                        .foregroundStyle(Color.white.opacity(0.88))
                }
            }
            .buttonStyle(.plain)
            .help("关闭控制中心")
        }
    }

    // MARK: - 7-Tab Segmented Bar (32 pt)

    private var segmentedTabBar: some View {
        HStack(spacing: 0) {
            ForEach(MacHubTab.allCases) { tab in
                let selected = (currentTab == tab)
                Button {
                    withAnimation(.spring(response: 0.26, dampingFraction: 0.86)) {
                        session.openControlHub(tab: tab)
                    }
                } label: {
                    ZStack {
                        if selected {
                            RoundedRectangle(cornerRadius: 8, style: .continuous)
                                .fill(Color(hex: 0x0A84FF).opacity(0.92))
                                .overlay(
                                    RoundedRectangle(cornerRadius: 8, style: .continuous)
                                        .strokeBorder(Color.white.opacity(0.24), lineWidth: 0.7)
                                )
                                .matchedGeometryEffect(id: "hub-tab-pill", in: tabNamespace)
                        }
                        Text(tab.label)
                            .font(.system(size: 12, weight: selected ? .semibold : .medium))
                            .foregroundStyle(selected ? .white : Color.white.opacity(0.84))
                    }
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
            }
        }
        .padding(3)
        .background(glassCardBackground(cornerRadius: 10))
    }

    // MARK: - Tab Body Router

    @ViewBuilder
    private var tabBodyContent: some View {
        switch currentTab {
        case .quick:
            quickTabView
        case .quality:
            qualityTabView
        case .screen:
            screenTabView
        case .security:
            securityTabView
        case .tools:
            toolsTabView
        case .network:
            networkTabView
        case .layout:
            layoutTabView
        }
    }

    // MARK: - 1. 快捷 Tab

    private var quickTabView: some View {
        VStack(alignment: .leading, spacing: 11) {
            let cols = Array(repeating: GridItem(.flexible(), spacing: 8), count: 4)
            LazyVGrid(columns: cols, spacing: 8) {
                hubTile(title: "退出远控", symbol: "power", active: false, danger: true) {
                    actions.onExitSession()
                }
                hubTile(title: session.isFullscreen ? "退出全屏" : "画面全屏", symbol: "arrow.up.left.and.arrow.down.right", active: session.isFullscreen) {
                    actions.onToggleFullscreen()
                }
                hubTile(title: "声音", symbol: session.audioMuted ? "speaker.slash.fill" : "speaker.wave.2.fill", active: !session.audioMuted) {
                    actions.onToggleMute()
                }
                hubTile(title: "仅观看", symbol: "eye.fill", active: session.viewOnly) {
                    actions.onToggleViewOnly()
                }

                if !session.viewOnly {
                    let dispCount = max(1, bridge.displays.count)
                    let dispOrd = MacDisplaySelectionHelper.activeOrdinal(in: bridge.displays, activeIndex: bridge.activeDisplayIndex)
                    let dispLbl = dispCount > 1 ? "屏\(dispOrd)/\(dispCount)" : "切换屏幕"
                    hubTile(title: dispLbl, symbol: "display.2", active: false) {
                        actions.onNextDisplay()
                    }
                    hubTile(title: "隐私防窥", symbol: "eye.slash.fill", active: session.privacyActive) {
                        actions.onTogglePrivacy()
                    }
                    hubTile(title: "文件传输", symbol: "folder.fill", active: session.showFileDrawer) {
                        actions.onOpenFileDrawer()
                    }
                    hubTile(title: "最小化", symbol: "minus.rectangle", active: false) {
                        actions.onMinimizeWindow()
                    }
                } else {
                    hubTile(title: session.annotateMode ? "关闭批注" : "屏幕批注", symbol: "pencil.tip.crop.circle", active: session.annotateMode) {
                        actions.onToggleAnnotate()
                    }
                    hubTile(title: "清除批注", symbol: "eraser.fill", active: false) {
                        actions.onClearAnnotations()
                    }
                    hubTile(title: "文件传输", symbol: "folder.fill", active: session.showFileDrawer) {
                        actions.onOpenFileDrawer()
                    }
                    hubTile(title: "最小化", symbol: "minus.rectangle", active: false) {
                        actions.onMinimizeWindow()
                    }
                }
            }

            if !session.viewOnly {
                glassSectionCard {
                    switchRow(
                        icon: "doc.on.clipboard",
                        title: "剪贴板同步",
                        isOn: Binding(
                            get: { session.clipboardMode != .disabled },
                            set: { on in actions.onSetClipboardMode(on ? .bidirectional : .disabled) }
                        )
                    )
                    cardDivider
                    switchRow(
                        icon: "speaker.slash.fill",
                        title: "被控静音",
                        isOn: Binding(
                            get: { session.hostMuted },
                            set: { _ in actions.onToggleHostMute() }
                        )
                    )
                    cardDivider
                    switchRow(
                        icon: "waveform.path.ecg",
                        title: "左上角网络浮窗",
                        isOn: Binding(
                            get: { session.showNetHud },
                            set: { _ in actions.onToggleNetHud() }
                        )
                    )
                }

                VStack(alignment: .leading, spacing: 6) {
                    sectionTitle("快捷指令")
                    HStack(spacing: 7) {
                        quickCmdPill("显示桌面") {
                            actions.onSendShortcutChord([0x5B, 0x44])
                        }
                        quickCmdPill("任务管理") {
                            actions.onOpenTaskManager()
                        }
                        quickCmdPill("CAD") {
                            sendCtrlAltDel()
                        }
                        quickCmdPill("锁屏") {
                            actions.onLockHost()
                        }
                    }
                }
            }

            actionBannerButton(icon: "arrow.clockwise", title: "刷新画面", tint: Color(hex: 0x0A84FF)) {
                actions.onRequestIdr()
            }

            #if QLINK_DEV_CHANNEL
            Button {
                actions.onToggleAutoTest()
            } label: {
                HStack(spacing: 8) {
                    Image(systemName: session.autoTestRunning ? "stop.circle.fill" : "bolt.horizontal.circle.fill")
                        .font(.system(size: 13.5, weight: .semibold))
                    Text(session.autoTestRunning ? "停止 Dev 全功能自测" : "Dev 全功能自测")
                        .font(.system(size: 12.5, weight: .semibold))
                    Spacer()
                }
                .foregroundStyle(session.autoTestRunning ? Color(hex: 0xFECACA) : Color(hex: 0x7DD3FC))
                .padding(.horizontal, 12)
                .frame(height: 34)
                .background(
                    RoundedRectangle(cornerRadius: 10, style: .continuous)
                        .fill(session.autoTestRunning ? Color.red.opacity(0.32) : Color(hex: 0x0284C7).opacity(0.24))
                )
                .overlay(
                    RoundedRectangle(cornerRadius: 10, style: .continuous)
                        .strokeBorder(session.autoTestRunning ? Color.red.opacity(0.52) : Color(hex: 0x38BDF8).opacity(0.45), lineWidth: 0.9)
                )
            }
            .buttonStyle(.plain)
            #endif
        }
    }

    // MARK: - 2. 画质 Tab (6 FPS + 6 Quality + 4:2:0 / 4:4:4)

    private var qualityTabView: some View {
        VStack(alignment: .leading, spacing: 12) {
            VStack(alignment: .leading, spacing: 6) {
                sectionTitle("帧率")
                HStack(spacing: 0) {
                    ForEach(MacFpsTier.allCases) { fps in
                        let sel = (session.targetFps == fps)
                        Button {
                            actions.onSetFpsTier(fps)
                        } label: {
                            Text(fps.label)
                                .font(.system(size: 11.5, weight: sel ? .semibold : .medium))
                                .foregroundStyle(sel ? .white : Color.white.opacity(0.9))
                                .frame(maxWidth: .infinity, maxHeight: .infinity)
                                .background(
                                    RoundedRectangle(cornerRadius: 7.5, style: .continuous)
                                        .fill(sel ? Color(hex: 0x0A84FF).opacity(0.92) : Color.clear)
                                )
                        }
                        .buttonStyle(.plain)
                    }
                }
                .padding(3)
                .frame(height: 34)
                .background(glassCardBackground(cornerRadius: 10))
            }

            VStack(alignment: .leading, spacing: 6) {
                sectionTitle("画质")
                HStack(spacing: 0) {
                    ForEach(MacQualityTier.allCases) { tier in
                        let sel = (session.qualityTier == tier)
                        Button {
                            actions.onSetQualityTier(tier)
                        } label: {
                            VStack(spacing: 1) {
                                Text(tier.title)
                                    .font(.system(size: 12, weight: sel ? .semibold : .medium))
                                    .foregroundStyle(sel ? .white : Color.white.opacity(0.94))
                                Text(tier.subtitle)
                                    .font(.system(size: 10, weight: .medium))
                                    .foregroundStyle(sel ? Color.white.opacity(0.88) : Color.white.opacity(0.55))
                            }
                            .frame(maxWidth: .infinity, maxHeight: .infinity)
                            .background(
                                RoundedRectangle(cornerRadius: 7.5, style: .continuous)
                                    .fill(sel ? Color(hex: 0x0A84FF).opacity(0.92) : Color.clear)
                            )
                        }
                        .buttonStyle(.plain)
                    }
                }
                .padding(3)
                .frame(height: 46)
                .background(glassCardBackground(cornerRadius: 10))
            }

            VStack(alignment: .leading, spacing: 6) {
                sectionTitle("色彩")
                HStack(spacing: 0) {
                    segmentedOptionButton(title: "常规 4:2:0", selected: !session.trueColor444) {
                        actions.onSetTrueColor444(false)
                    }
                    segmentedOptionButton(title: "真彩 4:4:4", selected: session.trueColor444) {
                        actions.onSetTrueColor444(true)
                    }
                }
                .padding(3)
                .frame(height: 34)
                .background(glassCardBackground(cornerRadius: 10))
            }

            glassSectionCard {
                switchRow(
                    icon: "antenna.radiowaves.left.and.right",
                    title: "中转辅助",
                    iconColor: telemetryStore.telemetry.isRelayOnly ? .orange : (session.relayAssist ? Color(hex: 0x0A84FF) : Color.white.opacity(0.65)),
                    isOn: Binding(
                        get: { session.relayAssist },
                        set: { _ in actions.onToggleRelayAssist() }
                    )
                )
            }

            actionBannerButton(icon: "arrow.clockwise", title: "刷新画面", tint: Color(hex: 0x0A84FF)) {
                actions.onRequestIdr()
            }
        }
    }

    // MARK: - 3. 屏幕 Tab

    private var screenTabView: some View {
        ScrollView(.vertical, showsIndicators: false) {
            VStack(alignment: .leading, spacing: 11) {
                glassSectionCard {
                    switchRow(
                        icon: "arrow.up.left.and.arrow.down.right",
                        title: "画面全屏",
                        isOn: Binding(
                            get: { session.isFullscreen },
                            set: { _ in actions.onToggleFullscreen() }
                        )
                    )
                    cardDivider
                    switchRow(
                        icon: "rectangle.arrowtriangle.2.outward",
                        title: "拉伸铺满（适应/铺满切换）",
                        isOn: Binding(
                            get: { session.scaleFill },
                            set: { _ in actions.onToggleScaleFill() }
                        )
                    )
                }

                VStack(alignment: .leading, spacing: 6) {
                    sectionTitle("画面缩放")
                    HStack(spacing: 0) {
                        ForEach([UInt32(100), 85, 75, 50], id: \.self) { pct in
                            segmentedOptionButton(title: "\(pct)%", selected: session.scalePct == pct) {
                                actions.onSetScalePct(pct)
                            }
                        }
                    }
                    .padding(3)
                    .frame(height: 34)
                    .background(glassCardBackground(cornerRadius: 10))
                }

                VStack(alignment: .leading, spacing: 6) {
                    let dispTotal = max(1, bridge.displays.count)
                    let dispOrd = MacDisplaySelectionHelper.activeOrdinal(in: bridge.displays, activeIndex: bridge.activeDisplayIndex)
                    sectionTitle("多屏 (\(dispOrd)/\(dispTotal))")
                    HStack(spacing: 8) {
                        glassPillButton(title: "上一屏") {
                            actions.onPrevDisplay()
                        }
                        glassPillButton(title: "下一屏") {
                            actions.onNextDisplay()
                        }
                    }
                    if bridge.displays.count > 1 {
                        ScrollView(.horizontal, showsIndicators: false) {
                            HStack(spacing: 6) {
                                ForEach(Array(bridge.displays.enumerated()), id: \.element.index) { pos, d in
                                    let sel = (d.index == bridge.activeDisplayIndex)
                                    Button {
                                        actions.onSwitchDisplay(d.index)
                                    } label: {
                                        Text("\(d.friendly_name.isEmpty ? "显示器 \(pos + 1)" : d.friendly_name) (\(d.width)×\(d.height))")
                                            .font(.system(size: 11, weight: sel ? .semibold : .regular))
                                            .foregroundStyle(sel ? .white : Color.white.opacity(0.84))
                                            .padding(.horizontal, 10)
                                            .padding(.vertical, 5)
                                            .background(
                                                Group {
                                                    if sel {
                                                        RoundedRectangle(cornerRadius: 8, style: .continuous)
                                                            .fill(Color(hex: 0x0A84FF).opacity(0.85))
                                                    } else {
                                                        glassCardBackground(cornerRadius: 8)
                                                    }
                                                }
                                            )
                                    }
                                    .buttonStyle(.plain)
                                }
                            }
                        }
                    }
                }

                VStack(alignment: .leading, spacing: 6) {
                    let encName = telemetryStore.telemetry.encoderName
                    let isSrActive = encName.localizedCaseInsensitiveContains("SuperRes")
                        || encName.contains("NIS")
                        || encName.contains("FSR")
                        || encName.contains("XeSS")
                    let activeTier: String? = isSrActive ? (telemetryStore.telemetry.activeWidth >= 3200 ? "4K" : "2K") : nil
                    HStack(spacing: 6) {
                        sectionTitle("GPU 无损超分")
                        Spacer()
                        Text(activeTier.map { "已开启 \($0)" } ?? "原生输出")
                            .font(.system(size: 10.5, weight: .medium))
                            .foregroundStyle(isSrActive ? Color(hex: 0x6EBFFF) : Color.white.opacity(0.55))
                    }
                    HStack(spacing: 6) {
                        ForEach([("原生", "sr:off", !isSrActive), ("2K 超分", "sr:2k", activeTier == "2K"), ("4K 超分", "sr:4k", activeTier == "4K")], id: \.1) { item in
                            Button {
                                actions.onSetResolution(item.1)
                            } label: {
                                Text(item.0)
                                    .font(.system(size: 11, weight: item.2 ? .semibold : .medium))
                                    .foregroundStyle(item.2 ? .white : Color.white.opacity(0.88))
                                    .frame(maxWidth: .infinity)
                                    .frame(height: 28)
                                    .background {
                                        if item.2 {
                                            RoundedRectangle(cornerRadius: 8, style: .continuous)
                                                .fill(Color(hex: 0x0A84FF).opacity(0.85))
                                                .overlay(
                                                    RoundedRectangle(cornerRadius: 8, style: .continuous)
                                                        .strokeBorder(Color.white.opacity(0.28), lineWidth: 0.85)
                                                )
                                        } else {
                                            glassCardBackground(cornerRadius: 8)
                                        }
                                    }
                            }
                            .buttonStyle(.plain)
                        }
                    }
                }

                VStack(alignment: .leading, spacing: 6) {
                    let allModes = availableResolutionModes()
                    let resolutionChoices = allModes.filter { $0 != "restore" }
                    let currentRes = "\(telemetryStore.telemetry.activeWidth)x\(telemetryStore.telemetry.activeHeight)"
                    let cols = Array(repeating: GridItem(.flexible(), spacing: 6), count: 3)
                    HStack {
                        sectionTitle("远端分辨率切换 (\(resolutionChoices.count))")
                        Spacer()
                        Button {
                            actions.onSetResolution("restore")
                        } label: {
                            Text("恢复原生")
                                .font(.system(size: 10.5, weight: .medium))
                                .foregroundStyle(Color(hex: 0x6EBFFF))
                                .padding(.horizontal, 8)
                                .padding(.vertical, 3)
                                .background(Color(hex: 0x0A84FF).opacity(0.16), in: Capsule())
                                .overlay(Capsule().strokeBorder(Color(hex: 0x0A84FF).opacity(0.35), lineWidth: 0.75))
                        }
                        .buttonStyle(.plain)
                    }
                    if resolutionChoices.count > 9 {
                        ScrollView(.vertical, showsIndicators: true) {
                            LazyVGrid(columns: cols, spacing: 6) {
                                resolutionModeButtons(resolutionChoices, currentRes: currentRes)
                            }
                        }
                        .frame(maxHeight: 110)
                    } else {
                        LazyVGrid(columns: cols, spacing: 6) {
                            resolutionModeButtons(resolutionChoices, currentRes: currentRes)
                        }
                    }
                }

                VStack(alignment: .leading, spacing: 6) {
                    sectionTitle("虚拟屏 · \(session.vddSoloActive ? "独占熄屏" : session.vddStatusText)")
                    HStack(spacing: 8) {
                        glassPillButton(title: "+ 扩展虚屏", disabled: targetIsMacOS) {
                            actions.onVddExtend()
                        }
                        glassPillButton(title: "独占熄屏", highlighted: session.vddSoloActive, disabled: targetIsMacOS) {
                            actions.onVddSolo()
                        }
                    }
                    glassPillButton(title: "关闭虚拟屏", textColor: Color.white.opacity(0.75), disabled: targetIsMacOS) {
                        actions.onVddDestroyAll()
                    }
                    if targetIsMacOS {
                        Text("macOS 被控端受系统 DriverKit 限制，暂不支持虚拟显示器扩展。")
                            .font(.system(size: 11))
                            .foregroundStyle(Color.orange.opacity(0.9))
                            .padding(.top, 2)
                    }
                }
            }
        }
    }

    // MARK: - 4. 安全 Tab (+ 14 防窥壁纸子选择器)

    private var securityTabView: some View {
        Group {
            if !session.securityWallpaperViewOpen {
                ScrollView(.vertical, showsIndicators: false) {
                    VStack(alignment: .leading, spacing: 10) {
                        glassSectionCard {
                            switchRow(icon: "lock.rotation", title: "断开锁屏", isOn: Binding(get: { session.lockOnDisconnect }, set: { _ in actions.onToggleLockOnDisconnect() }))
                            cardDivider
                            switchRow(icon: "lock.open.fill", title: "自动解锁", isOn: Binding(get: { session.autoUnlockEnabled }, set: { _ in actions.onToggleAutoUnlock() }))
                            cardDivider
                            switchRow(icon: "speaker.slash.fill", title: "被控静音", isOn: Binding(get: { session.hostMuted }, set: { _ in actions.onToggleHostMute() }))
                            cardDivider
                            switchRow(icon: "speaker.wave.2", title: "退出恢复静音", isOn: Binding(get: { session.restoreMuteOnExit }, set: { _ in actions.onToggleRestoreMuteOnExit() }))
                            cardDivider
                            switchRow(icon: "eye.slash.fill", title: "隐私防窥", isOn: Binding(get: { session.privacyActive }, set: { _ in actions.onTogglePrivacy() }))
                            cardDivider
                            switchRow(icon: "eye.fill", title: "只看模式", isOn: Binding(get: { session.viewOnly }, set: { _ in actions.onToggleViewOnly() }))
                        }

                        VStack(alignment: .leading, spacing: 5) {
                            sectionTitle("剪贴板策略（4 模式）")
                            HStack(spacing: 0) {
                                ForEach(MacClipboardSyncMode.allCases) { mode in
                                    segmentedOptionButton(title: mode.shortLabel, selected: session.clipboardMode == mode) {
                                        actions.onSetClipboardMode(mode)
                                    }
                                }
                            }
                            .padding(3)
                            .frame(height: 32)
                            .background(glassCardBackground(cornerRadius: 10))
                        }

                        let wpMeta = MacPrivacyWallpaperPreset.resolve(session.privacyWallpaperId)
                        Button {
                            withAnimation(.easeInOut(duration: 0.18)) {
                                session.securityWallpaperViewOpen = true
                            }
                        } label: {
                            HStack(spacing: 10) {
                                Image(systemName: "photo.on.rectangle.angled")
                                    .font(.system(size: 13.5))
                                    .foregroundStyle(Color(hex: 0x0A84FF))
                                    .frame(width: 20)
                                Text("隐私壁纸")
                                    .font(.system(size: 13))
                                    .foregroundStyle(Color.white.opacity(0.95))
                                Spacer()
                                Text(wpMeta.label)
                                    .font(.system(size: 12))
                                    .foregroundStyle(Color(hex: 0x0A84FF))
                                Image(systemName: "chevron.right")
                                    .font(.system(size: 11, weight: .semibold))
                                    .foregroundStyle(Color.white.opacity(0.55))
                            }
                            .padding(.horizontal, 12)
                            .frame(height: 38)
                            .background(glassCardBackground(cornerRadius: 10))
                        }
                        .buttonStyle(.plain)

                        if let unlockErr = session.unlockFailureBanner, !unlockErr.isEmpty {
                            HStack(alignment: .top, spacing: 7) {
                                Image(systemName: "exclamationmark.triangle.fill")
                                    .font(.system(size: 11.5))
                                    .foregroundStyle(Color(hex: 0xFF6961))
                                    .padding(.top, 1)
                                Text(unlockErr)
                                    .font(.system(size: 11))
                                    .foregroundStyle(Color.white.opacity(0.88))
                                    .fixedSize(horizontal: false, vertical: true)
                            }
                            .padding(.horizontal, 10)
                            .padding(.vertical, 8)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .background(Color(hex: 0xFF453A).opacity(0.18), in: RoundedRectangle(cornerRadius: 9, style: .continuous))
                            .overlay(RoundedRectangle(cornerRadius: 9, style: .continuous).strokeBorder(Color(hex: 0xFF6961).opacity(0.35), lineWidth: 0.8))
                        }

                        if bridge.hostSessionLocked && session.autoUnlockConfigured {
                            Button {
                                actions.onUnlockHostNow()
                            } label: {
                                HStack(spacing: 10) {
                                    Image(systemName: "lock.open.fill")
                                        .font(.system(size: 13.5))
                                    Text("立即解锁远端")
                                        .font(.system(size: 13, weight: .semibold))
                                    Spacer()
                                }
                                .foregroundStyle(Color(hex: 0x4ADE80))
                                .padding(.horizontal, 12)
                                .frame(height: 36)
                                .background(Color(hex: 0x34C759).opacity(0.20), in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                                .overlay(RoundedRectangle(cornerRadius: 10, style: .continuous).strokeBorder(Color(hex: 0x34C759).opacity(0.45), lineWidth: 0.9))
                            }
                            .buttonStyle(.plain)
                        }

                        actionBannerButton(icon: "lock.fill", title: "锁定远端屏幕", tint: .orange) {
                            actions.onLockHost()
                        }
                    }
                }
            } else {
                // 14 种防窥壁纸子选择器
                VStack(spacing: 10) {
                    let curPreset = MacPrivacyWallpaperPreset.resolve(session.privacyWallpaperId)
                    Button {
                        withAnimation(.easeInOut(duration: 0.18)) {
                            session.securityWallpaperViewOpen = false
                        }
                    } label: {
                        HStack(spacing: 6) {
                            Image(systemName: "chevron.left")
                                .font(.system(size: 11.5, weight: .semibold))
                                .foregroundStyle(Color(hex: 0x0A84FF))
                            Text("返回")
                                .font(.system(size: 13, weight: .semibold))
                                .foregroundStyle(Color(hex: 0x0A84FF))
                            Spacer()
                            Text(curPreset.label)
                                .font(.system(size: 12))
                                .foregroundStyle(Color.white.opacity(0.65))
                        }
                        .padding(.horizontal, 12)
                        .frame(height: 32)
                        .background(glassCardBackground(cornerRadius: 9.5))
                    }
                    .buttonStyle(.plain)

                    ScrollView(.vertical, showsIndicators: true) {
                        LazyVGrid(columns: [GridItem(.flexible(), spacing: 8), GridItem(.flexible(), spacing: 8)], spacing: 8) {
                            ForEach(MacPrivacyWallpaperPreset.allPresets) { preset in
                                let selected = (preset.id == curPreset.id)
                                Button {
                                    actions.onSelectPrivacyWallpaper(preset.id)
                                } label: {
                                    VStack(spacing: 4) {
                                        ZStack(alignment: .topTrailing) {
                                            if let asset = preset.assetName, let nsImg = NSImage(named: asset) {
                                                Image(nsImage: nsImg)
                                                    .resizable()
                                                    .aspectRatio(16.0 / 9.0, contentMode: .fill)
                                                    .clipped()
                                            } else {
                                                ZStack {
                                                    Color(red: 0.03, green: 0.04, blue: 0.06)
                                                    Image(systemName: "lock.fill")
                                                        .font(.system(size: 14))
                                                        .foregroundStyle(Color.white.opacity(0.55))
                                                }
                                                .aspectRatio(16.0 / 9.0, contentMode: .fit)
                                            }

                                            if selected {
                                                ZStack {
                                                    Circle()
                                                        .fill(Color(hex: 0x0A84FF))
                                                        .frame(width: 16, height: 16)
                                                    Image(systemName: "checkmark")
                                                        .font(.system(size: 9, weight: .bold))
                                                        .foregroundStyle(.white)
                                                }
                                                .padding(4)
                                            }
                                        }
                                        .clipShape(RoundedRectangle(cornerRadius: 6, style: .continuous))
                                        .overlay(
                                            RoundedRectangle(cornerRadius: 6, style: .continuous)
                                                .strokeBorder(selected ? Color(hex: 0x0A84FF) : Color.white.opacity(0.14), lineWidth: selected ? 1.4 : 0.8)
                                        )

                                        Text(preset.label)
                                            .font(.system(size: 11.5, weight: selected ? .semibold : .regular))
                                            .foregroundStyle(selected ? Color(hex: 0x6EBFFF) : Color.white.opacity(0.9))
                                            .lineLimit(1)
                                    }
                                    .padding(5)
                                    .background(
                                        RoundedRectangle(cornerRadius: 10, style: .continuous)
                                            .fill(selected ? Color(hex: 0x0A84FF).opacity(0.22) : Color.white.opacity(0.055))
                                    )
                                    .overlay(
                                        RoundedRectangle(cornerRadius: 10, style: .continuous)
                                            .strokeBorder(selected ? Color(hex: 0x0A84FF).opacity(0.75) : Color.white.opacity(0.08), lineWidth: 0.9)
                                    )
                                }
                                .buttonStyle(.plain)
                            }
                        }
                    }
                }
            }
        }
    }

    // MARK: - 5. 工具 Tab

    private var toolsTabView: some View {
        ScrollView(.vertical, showsIndicators: true) {
            VStack(alignment: .leading, spacing: 11) {
                glassSectionCard {
                    switchRow(icon: "mic.fill", title: "麦克风", isOn: Binding(get: { session.micEnabled }, set: { _ in actions.onToggleMic() }))
                    cardDivider
                    switchRow(icon: "cursorarrow.and.square.on.square.dashed", title: "游戏锁鼠（Esc / ⌃⌥⇧ 退出）", isOn: Binding(get: { session.mouseLocked }, set: { _ in actions.onToggleMouseLock() }))
                    cardDivider
                    switchRow(icon: "pencil.tip.crop.circle", title: "屏幕批注", isOn: Binding(get: { session.annotateMode }, set: { _ in actions.onToggleAnnotate() }))
                }

                VStack(alignment: .leading, spacing: 6) {
                    sectionTitle("远程子窗口与工具")
                    glassSectionCard {
                        navRow(icon: "folder.fill", iconColor: Color(hex: 0x0A84FF), title: "文件传输抽屉") {
                            actions.onOpenFileDrawer()
                        }
                        cardDivider
                        navRow(icon: "terminal.fill", iconColor: Color(hex: 0x30D158), title: "打开远程终端") {
                            actions.onOpenTerminalWindow()
                        }
                        cardDivider
                        navRow(icon: "network", iconColor: Color(hex: 0x7D7AFF), title: "端口映射管理") {
                            actions.onOpenPortForwardModal()
                        }
                        cardDivider
                        navRow(icon: "arrow.down.doc.fill", iconColor: Color.white.opacity(0.75), title: "打开本地下载目录") {
                            actions.onOpenLocalDownloads()
                        }
                    }
                }

                VStack(alignment: .leading, spacing: 6) {
                    sectionTitle("快捷应用")
                    glassSectionCard {
                        navRow(icon: "folder", iconColor: Color.white.opacity(0.75), title: targetIsMacOS ? "访达 Finder" : "资源管理器") {
                            actions.onLaunchRemoteApp(targetIsMacOS ? "com.apple.finder" : "explorer.exe", "文件管理器")
                        }
                        cardDivider
                        navRow(icon: "doc.text", iconColor: Color.white.opacity(0.75), title: targetIsMacOS ? "文本编辑" : "记事本") {
                            actions.onLaunchRemoteApp(targetIsMacOS ? "com.apple.TextEdit" : "notepad.exe", "文本编辑")
                        }
                        cardDivider
                        navRow(icon: "plus.slash.minus", iconColor: Color.white.opacity(0.75), title: "计算器") {
                            actions.onLaunchRemoteApp(targetIsMacOS ? "com.apple.calculator" : "calc.exe", "计算器")
                        }
                        cardDivider
                        navRow(icon: "gearshape", iconColor: Color.white.opacity(0.75), title: "系统设置") {
                            actions.onLaunchRemoteApp(targetIsMacOS ? "com.apple.systempreferences" : "ms-settings:", "系统设置")
                        }
                    }
                }

                VStack(alignment: .leading, spacing: 6) {
                    sectionTitle("系统与电源")
                    glassSectionCard {
                        navRow(icon: "lock.fill", title: "锁定桌面", hint: targetIsMacOS ? "⌃⌘Q" : "Win+L") {
                            actions.onLockHost()
                        }
                        cardDivider
                        navRow(icon: "list.bullet.rectangle", title: "任务管理", hint: targetIsMacOS ? "活动监视器" : "Ctrl+Shift+Esc") {
                            actions.onOpenTaskManager()
                        }
                        cardDivider
                        navRow(icon: "shield.lefthalf.filled", title: "安全组合键", hint: "Ctrl+Alt+Del") {
                            sendCtrlAltDel()
                        }
                        cardDivider
                        navRow(icon: "square.grid.2x2", title: "多任务视图", hint: "Win+Tab") {
                            actions.onSendShortcutChord([0x5B, 0x09])
                        }
                        cardDivider
                        navRow(icon: "macwindow.on.rectangle", title: "显示桌面", hint: "Win+D") {
                            actions.onSendShortcutChord([0x5B, 0x44])
                        }
                        cardDivider
                        navRow(icon: "rectangle.on.rectangle", title: "切换窗口", hint: "Alt+Tab") {
                            actions.onSendShortcutChord([0xA4, 0x09])
                        }
                        cardDivider
                        let updateArmed = (session.pendingPowerConfirm == "update_host")
                        navRow(
                            icon: "arrow.down.circle",
                            iconColor: updateArmed ? Color(hex: 0x0A84FF) : Color.white.opacity(0.85),
                            title: updateArmed ? "再次点击确认一键更新被控端" : "一键更新被控端",
                            titleColor: updateArmed ? Color(hex: 0x64B5F6) : Color.white.opacity(0.95),
                            hint: updateArmed ? "确认" : "自动重连"
                        ) {
                            if session.armOrConfirmPower("update_host") {
                                actions.onUpdateHost()
                            }
                        }
                        cardDivider
                        let rebootArmed = (session.pendingPowerConfirm == "reboot")
                        navRow(
                            icon: "arrow.counterclockwise",
                            iconColor: rebootArmed ? Color(hex: 0xFF453A) : Color.white.opacity(0.75),
                            title: rebootArmed ? "再次点击确认重启" : "重启电脑",
                            titleColor: rebootArmed ? Color(hex: 0xFF8278) : Color.white.opacity(0.95),
                            hint: rebootArmed ? "确认" : ""
                        ) {
                            if session.armOrConfirmPower("reboot") {
                                actions.onRebootHost()
                            }
                        }
                        cardDivider
                        let shutArmed = (session.pendingPowerConfirm == "shutdown")
                        navRow(
                            icon: "power",
                            iconColor: Color(hex: 0xFF5652),
                            title: shutArmed ? "再次点击确认关机" : "关机",
                            titleColor: shutArmed ? Color(hex: 0xFF8278) : Color.white.opacity(0.95),
                            hint: shutArmed ? "确认" : ""
                        ) {
                            if session.armOrConfirmPower("shutdown") {
                                actions.onShutdownHost()
                            }
                        }
                    }
                }
            }
        }
    }

    // MARK: - 6. 网络 Tab

    private var networkTabView: some View {
        let t = telemetryStore.telemetry
        let routeStr = bridge.isConnected ? (t.routeName.isEmpty ? "未知" : t.routeName) : (isAuditMode ? "LAN 直连" : "等待连接")
        let rttVal = isAuditMode && t.rttMs == 0 ? Float(14.2) : t.rttMs
        let fpsText = isAuditMode ? "60 fps" : (t.renderedFps.map { String(format: "%.0f fps", $0) } ?? "— fps")
        let delayVal = isAuditMode && t.displayFrameDelayMs <= 0.5 ? Float(18.4) : t.displayFrameDelayMs
        let capVal = isAuditMode && t.segmentedSumMs <= 0.1 ? Float(2.4) : t.capP50Ms
        let encVal = isAuditMode && t.segmentedSumMs <= 0.1 ? Float(4.2) : t.encP50Ms
        let netVal = isAuditMode && t.segmentedSumMs <= 0.1 ? Float(8.6) : t.netFecP50Ms
        let subVal = isAuditMode && t.segmentedSumMs <= 0.1 ? Float(1.4) : t.decP50Ms
        let presVal = isAuditMode && t.segmentedSumMs <= 0.1 ? Float(1.8) : t.presentP50Ms
        let hasSegments = isAuditMode || t.segmentedSumMs > 0.1
        let mbpsVal = isAuditMode && t.kbps == 0 ? Float(12.4) : (t.kbps / 1000.0)
        let resW = t.activeWidth > 0 ? t.activeWidth : (isAuditMode ? 2560 : 0)
        let resH = t.activeHeight > 0 ? t.activeHeight : (isAuditMode ? 1440 : 0)

        return ScrollView(.vertical, showsIndicators: false) {
            VStack(alignment: .leading, spacing: 11) {
                glassSectionCard {
                    kvRow("线路", routeStr)
                    cardDivider
                    kvRow("编解码 / 采集", "\(t.codecName.uppercased()) · \(t.captureMode)")
                    cardDivider
                    kvRow("延迟 (RTT / 帧估)", "\(rttVal > 0 ? String(format: "%.1f ms", rttVal) : "—") / \(delayVal > 0 ? String(format: "%.1f ms", delayVal) : "—")")
                    if hasSegments {
                        cardDivider
                        kvRow(
                            "分项 (采/编/网/提/显)",
                            String(format: "%.1f+%.1f+%.1f+%.1f+%.1f ms", capVal, encVal, netVal, subVal, presVal)
                        )
                    }
                    cardDivider
                    kvRow("光标模式", session.mouseLocked ? "游戏锁鼠" : (bridge.remoteCursorVisible ? "远端同步" : "隐藏"))
                    cardDivider
                    kvRow("丢包 / FEC", String(format: "%.1f%% · %u", t.lossPct, t.fecRecovered))
                    cardDivider
                    kvRow("渲染率 / 码率", String(format: "%@ · %.1f Mbps", fpsText, mbpsVal))
                    cardDivider
                    kvRow("分辨率 / 流量", "\(resW)×\(resH) · \(qFormatBytes(t.bytesRxTotal))")
                    cardDivider
                    kvRow("主机 / 本机 IP", "\(t.hostIp) / \(t.clientIp)")
                }

                if hasSegments {
                    Text("分项 p50：cap 采集 + enc 编码 + net 网络/FEC + sub 解码提交(非解码完成) + pres 上屏")
                        .font(.system(size: 10))
                        .foregroundStyle(Color.white.opacity(0.48))
                        .padding(.horizontal, 2)
                }

                glassSectionCard {
                    switchRow(
                        icon: "antenna.radiowaves.left.and.right",
                        title: "中转辅助",
                        iconColor: t.isRelayOnly ? .orange : (session.relayAssist ? Color(hex: 0x0A84FF) : Color.white.opacity(0.7)),
                        isOn: Binding(get: { session.relayAssist }, set: { _ in actions.onToggleRelayAssist() })
                    )
                    cardDivider
                    switchRow(
                        icon: "gauge.with.dots.needle.33percent",
                        title: "左上角网络浮窗",
                        isOn: Binding(get: { session.showNetHud }, set: { _ in actions.onToggleNetHud() })
                    )
                }

                actionBannerButton(icon: "keyboard", title: "查看会话信息与 macOS 快捷键", tint: Color(hex: 0x0A84FF)) {
                    actions.onOpenSessionInfo()
                }
            }
        }
    }

    // MARK: - 7. 布局 Tab

    private var layoutTabView: some View {
        VStack(alignment: .leading, spacing: 8) {
            sectionTitle("形态")
            HStack(spacing: 0) {
                ForEach(MacBarLayoutChoice.allCases) { choice in
                    let sel = (session.uiConfig.layoutChoice == choice)
                    segmentedOptionButton(title: choice.label, selected: sel) {
                        actions.onSelectLayoutChoice(choice)
                    }
                }
            }
            .padding(3)
            .frame(height: 31)
            .background(glassCardBackground(cornerRadius: 10))

            if session.uiConfig.mode == .topBar {
                HStack(spacing: 0) {
                    ForEach(MacTopBarAlign.allCases, id: \.rawValue) { align in
                        let sel = (session.uiConfig.topbarAlign == align)
                        segmentedOptionButton(title: align.label, selected: sel) {
                            actions.onSelectTopBarAlign(align)
                        }
                    }
                }
                .padding(3)
                .frame(height: 31)
                .background(glassCardBackground(cornerRadius: 10))
            }

            if session.uiConfig.mode != .floatingBall {
                glassSectionCard {
                    switchRow(
                        icon: "pin.fill",
                        title: "自动隐藏",
                        isOn: Binding(
                            get: { !session.uiConfig.pinned },
                            set: { _ in actions.onTogglePinned() }
                        )
                    )
                }
            } else {
                Text("拖动贴边 · 闲置半藏")
                    .font(.system(size: 11.5, weight: .medium))
                    .foregroundStyle(Color(hex: 0xA4D4FF))
                    .frame(maxWidth: .infinity)
                    .frame(height: 28)
                    .background(Color(hex: 0x0A84FF).opacity(0.15), in: RoundedRectangle(cornerRadius: 9, style: .continuous))
                    .overlay(RoundedRectangle(cornerRadius: 9, style: .continuous).strokeBorder(Color(hex: 0x0A84FF).opacity(0.32), lineWidth: 0.8))
            }

            HStack {
                sectionTitle("预设")
                Spacer()
                Button("恢复默认") {
                    actions.onResetLayoutDefaults()
                }
                .buttonStyle(.plain)
                .font(.system(size: 11, weight: .medium))
                .foregroundStyle(Color(hex: 0x0A84FF))
            }

            let activePreset = session.uiConfig.activePreset()
            HStack(spacing: 0) {
                ForEach(MacBarPreset.allCases) { preset in
                    segmentedOptionButton(title: preset.label, selected: activePreset == preset) {
                        actions.onApplyPreset(preset)
                    }
                }
            }
            .padding(3)
            .frame(height: 31)
            .background(glassCardBackground(cornerRadius: 10))

            sectionTitle("自定义功能 (\(session.uiConfig.items.count))")

            ScrollView(.vertical, showsIndicators: true) {
                VStack(spacing: 0) {
                    ForEach(Array(session.uiConfig.items.enumerated()), id: \.element.id) { idx, entry in
                        HStack(spacing: 8) {
                            Image(systemName: entry.id.sfSymbol)
                                .font(.system(size: 12.5))
                                .foregroundStyle(entry.enabled ? Color(hex: 0x0A84FF) : Color.white.opacity(0.55))
                                .frame(width: 18)

                            Text(entry.id.label)
                                .font(.system(size: 12.5))
                                .foregroundStyle(entry.enabled ? Color.white.opacity(0.95) : Color.white.opacity(0.6))
                                .lineLimit(1)

                            if entry.id == .netStats && session.showNetHud {
                                Text("左上角")
                                    .font(.system(size: 10, weight: .medium))
                                    .foregroundStyle(Color(hex: 0x0A84FF))
                            }

                            Spacer()

                            if idx > 0 {
                                Button {
                                    _ = session.uiConfig.moveItem(entry.id, delta: -1)
                                } label: {
                                    Image(systemName: "chevron.up")
                                        .font(.system(size: 10.5, weight: .semibold))
                                        .foregroundStyle(Color.white.opacity(0.65))
                                        .frame(width: 20, height: 22)
                                }
                                .buttonStyle(.plain)
                            }
                            if idx + 1 < session.uiConfig.items.count {
                                Button {
                                    _ = session.uiConfig.moveItem(entry.id, delta: 1)
                                } label: {
                                    Image(systemName: "chevron.down")
                                        .font(.system(size: 10.5, weight: .semibold))
                                        .foregroundStyle(Color.white.opacity(0.65))
                                        .frame(width: 20, height: 22)
                                }
                                .buttonStyle(.plain)
                            }

                            Toggle("", isOn: Binding(
                                get: { entry.enabled },
                                set: { _ in session.uiConfig.toggleItem(entry.id) }
                            ))
                            .labelsHidden()
                            .toggleStyle(.switch)
                            .controlSize(.mini)
                        }
                        .padding(.horizontal, 10)
                        .frame(height: 33)

                        if idx + 1 < session.uiConfig.items.count {
                            cardDivider
                        }
                    }
                }
                .background(glassCardBackground(cornerRadius: 10))
            }
        }
    }

    // MARK: - Helpers & Styled Subviews

    private func availableResolutionModes() -> [String] {
        MacDisplaySelectionHelper.resolutionModes(
            in: bridge.displays,
            activeIndex: bridge.activeDisplayIndex
        )
    }

    @ViewBuilder
    private func resolutionModeButtons(_ modes: [String], currentRes: String) -> some View {
        ForEach(modes, id: \.self) { mode in
            let isCurrent = !currentRes.hasPrefix("0x") && (mode == currentRes || mode.hasPrefix(currentRes + "@"))
            Button {
                actions.onSetResolution(mode)
            } label: {
                Text(mode)
                    .font(.system(size: 11, weight: isCurrent ? .semibold : .medium, design: .monospaced))
                    .foregroundStyle(isCurrent ? .white : Color.white.opacity(0.9))
                    .lineLimit(1)
                    .minimumScaleFactor(0.8)
                    .frame(maxWidth: .infinity)
                    .frame(height: 28)
                    .padding(.horizontal, 4)
                    .background {
                        if isCurrent {
                            RoundedRectangle(cornerRadius: 8, style: .continuous)
                                .fill(Color(hex: 0x0A84FF).opacity(0.85))
                                .overlay(
                                    RoundedRectangle(cornerRadius: 8, style: .continuous)
                                        .strokeBorder(Color.white.opacity(0.28), lineWidth: 0.85)
                                )
                        } else {
                            glassCardBackground(cornerRadius: 8)
                        }
                    }
            }
            .buttonStyle(.plain)
        }
    }

    private func sectionTitle(_ text: String) -> some View {
        Text(text)
            .font(.system(size: 11.5, weight: .medium))
            .foregroundStyle(Color.white.opacity(0.62))
            .padding(.leading, 2)
    }

    private func glassCardBackground(cornerRadius: CGFloat) -> some View {
        ZStack {
            RoundedRectangle(cornerRadius: cornerRadius, style: .continuous)
                .fill(.ultraThinMaterial)
            RoundedRectangle(cornerRadius: cornerRadius, style: .continuous)
                .fill(Color.white.opacity(0.045))
        }
        .overlay(
            RoundedRectangle(cornerRadius: cornerRadius, style: .continuous)
                .strokeBorder(Color.white.opacity(0.12), lineWidth: 0.85)
        )
    }

    private func glassSectionCard<Content: View>(@ViewBuilder content: () -> Content) -> some View {
        VStack(spacing: 0) {
            content()
        }
        .background(glassCardBackground(cornerRadius: 10))
    }

    private var cardDivider: some View {
        Rectangle()
            .fill(Color.white.opacity(0.075))
            .frame(height: 0.8)
            .padding(.leading, 36)
            .padding(.trailing, 12)
    }

    private func hubTile(title: String, symbol: String, active: Bool, danger: Bool = false, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            VStack(spacing: 5) {
                Image(systemName: symbol)
                    .font(.system(size: 15.5, weight: .semibold))
                    .foregroundStyle(
                        danger ? Color(hex: 0xFF5C58) : (active ? Color(hex: 0x6EBFFF) : Color.white.opacity(0.94))
                    )
                Text(title)
                    .font(.system(size: 11, weight: .medium))
                    .foregroundStyle(active ? Color(hex: 0x78C2FF) : Color.white.opacity(0.92))
                    .lineLimit(1)
            }
            .frame(maxWidth: .infinity)
            .frame(height: 54)
            .background {
                if active {
                    RoundedRectangle(cornerRadius: 10, style: .continuous)
                        .fill(Color(hex: 0x0A84FF).opacity(0.24))
                } else if danger {
                    RoundedRectangle(cornerRadius: 10, style: .continuous)
                        .fill(Color.red.opacity(0.14))
                } else {
                    ZStack {
                        RoundedRectangle(cornerRadius: 10, style: .continuous).fill(.ultraThinMaterial)
                        RoundedRectangle(cornerRadius: 10, style: .continuous).fill(Color.white.opacity(0.045))
                    }
                }
            }
            .overlay(
                RoundedRectangle(cornerRadius: 10, style: .continuous)
                    .strokeBorder(
                        active ? Color(hex: 0x0A84FF).opacity(0.68) : (danger ? Color.red.opacity(0.32) : Color.white.opacity(0.12)),
                        lineWidth: 0.9
                    )
            )
        }
        .buttonStyle(.plain)
    }

    private func switchRow(
        icon: String,
        title: String,
        iconColor: Color = Color.white.opacity(0.68),
        isOn: Binding<Bool>
    ) -> some View {
        HStack(spacing: 10) {
            Image(systemName: icon)
                .font(.system(size: 13.5))
                .foregroundStyle(iconColor)
                .frame(width: 20)
            Text(title)
                .font(.system(size: 13))
                .foregroundStyle(Color.white.opacity(0.95))
            Spacer()
            Toggle("", isOn: isOn)
                .labelsHidden()
                .toggleStyle(.switch)
                .controlSize(.small)
        }
        .padding(.horizontal, 12)
        .frame(height: 36)
    }

    private func navRow(
        icon: String,
        iconColor: Color = Color.white.opacity(0.68),
        title: String,
        titleColor: Color = Color.white.opacity(0.95),
        hint: String = "",
        action: @escaping () -> Void
    ) -> some View {
        Button(action: action) {
            HStack(spacing: 10) {
                Image(systemName: icon)
                    .font(.system(size: 13.5))
                    .foregroundStyle(iconColor)
                    .frame(width: 20)
                Text(title)
                    .font(.system(size: 13))
                    .foregroundStyle(titleColor)
                Spacer()
                if !hint.isEmpty {
                    Text(hint)
                        .font(.system(size: 11, design: .monospaced))
                        .foregroundStyle(Color.white.opacity(0.58))
                }
                Image(systemName: "chevron.right")
                    .font(.system(size: 10.5, weight: .semibold))
                    .foregroundStyle(Color.white.opacity(0.45))
            }
            .padding(.horizontal, 12)
            .frame(height: 36)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
    }

    private func kvRow(_ key: String, _ value: String) -> some View {
        HStack {
            Text(key)
                .font(.system(size: 11.5))
                .foregroundStyle(Color.white.opacity(0.62))
            Spacer()
            Text(value)
                .font(.system(size: 12, weight: .semibold, design: .monospaced))
                .foregroundStyle(Color.white.opacity(0.95))
                .lineLimit(1)
        }
        .padding(.horizontal, 12)
        .frame(height: 30)
    }

    private func quickCmdPill(_ title: String, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Text(title)
                .font(.system(size: 11.5, weight: .medium))
                .foregroundStyle(Color.white.opacity(0.92))
                .frame(maxWidth: .infinity)
                .frame(height: 32)
                .background(glassCardBackground(cornerRadius: 9))
        }
        .buttonStyle(.plain)
    }

    private func segmentedOptionButton(title: String, selected: Bool, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Text(title)
                .font(.system(size: 11.5, weight: selected ? .semibold : .medium))
                .foregroundStyle(selected ? .white : Color.white.opacity(0.88))
                .frame(maxWidth: .infinity, maxHeight: .infinity)
                .background(
                    RoundedRectangle(cornerRadius: 7.5, style: .continuous)
                        .fill(selected ? Color(hex: 0x0A84FF).opacity(0.92) : Color.clear)
                )
        }
        .buttonStyle(.plain)
    }

    private func glassPillButton(title: String, highlighted: Bool = false, textColor: Color = .white, disabled: Bool = false, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Text(title)
                .font(.system(size: 12.5, weight: highlighted ? .semibold : .medium))
                .foregroundStyle(disabled ? Color.white.opacity(0.38) : textColor)
                .frame(maxWidth: .infinity)
                .frame(height: 34)
                .background {
                    if highlighted {
                        RoundedRectangle(cornerRadius: 9.5, style: .continuous)
                            .fill(Color(hex: 0x0A84FF).opacity(0.92))
                    } else {
                        ZStack {
                            RoundedRectangle(cornerRadius: 9.5, style: .continuous).fill(.ultraThinMaterial)
                            RoundedRectangle(cornerRadius: 9.5, style: .continuous).fill(Color.white.opacity(0.045))
                        }
                    }
                }
                .overlay(
                    RoundedRectangle(cornerRadius: 9.5, style: .continuous)
                        .strokeBorder(highlighted ? Color.white.opacity(0.24) : Color.white.opacity(0.12), lineWidth: 0.85)
                )
        }
        .buttonStyle(.plain)
        .disabled(disabled)
    }

    private func actionBannerButton(icon: String, title: String, tint: Color, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            HStack(spacing: 10) {
                Image(systemName: icon)
                    .font(.system(size: 13.5, weight: .semibold))
                    .foregroundStyle(tint)
                    .frame(width: 20)
                Text(title)
                    .font(.system(size: 13))
                    .foregroundStyle(Color.white.opacity(0.95))
                Spacer()
            }
            .padding(.horizontal, 12)
            .frame(height: 36)
            .background(glassCardBackground(cornerRadius: 10))
        }
        .buttonStyle(.plain)
    }
}
#endif
