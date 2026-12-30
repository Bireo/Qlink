import QlinkCore
import SwiftUI
import UIKit

enum IOSDrawerRoute: Hashable {
    case main
    case keymapProfiles
    case keymapOther
    case quality
    case screen
    case screenResolution
    case screenScale
    case peripherals
    case security
    case securityPrivacy
    case tools
    case more
    case moreNetwork
    case moreAutoHide
    case moreBgKeepAlive
    case systemActions

    /// Content-adaptive sheet height capability:
    /// Compact short routes stay cleanly at 1/3 height; rich scrollable routes allow 1/3 <-> 2/3 expansion.
    var allowsExpandedHeight: Bool {
        switch self {
        case .main, .quality, .keymapProfiles, .keymapOther, .more, .moreNetwork,
             .security, .securityPrivacy, .screenResolution:
            return true
        case .screen, .screenScale, .peripherals, .tools, .moreAutoHide, .moreBgKeepAlive, .systemActions:
            return false
        }
    }
}

/// iOS 26 Native Liquid Glass Responsive Action Drawer:
/// - Portrait: Glass BottomSheet
/// - Landscape: Glass RightDrawer docked beside the 68pt vertical quick rail
/// Supports seamless 2nd/3rd-level push stack inside the glass surface.
struct IOSRemoteActionDrawerHost: View {
    @ObservedObject var bridge: QlinkBridge
    @ObservedObject private var telemetryStore: QlinkTelemetryStore
    @ObservedObject var store: RemoteSessionStore
    @ObservedObject var keymapStore: IOSKeymapStore

    let onRotateScreen: () -> Void
    let onToggleSound: () -> Void
    let onToggleRelayReconnect: (Bool) -> Void
    let onEnterPip: () -> Void
    let onExitPip: () -> Void
    let onExitRemote: () -> Void
    let onCloseDrawer: () -> Void
    var onTriggerFaceIdUnlock: (() -> Void)? = nil
    var onRequestExpand: (() -> Void)? = nil
    var onRouteCanExpandChanged: ((Bool) -> Void)? = nil
    var embeddedInSheet: Bool = false

    init(
        bridge: QlinkBridge,
        store: RemoteSessionStore,
        keymapStore: IOSKeymapStore,
        onRotateScreen: @escaping () -> Void,
        onToggleSound: @escaping () -> Void,
        onToggleRelayReconnect: @escaping (Bool) -> Void,
        onEnterPip: @escaping () -> Void,
        onExitPip: @escaping () -> Void,
        onExitRemote: @escaping () -> Void,
        onCloseDrawer: @escaping () -> Void,
        onTriggerFaceIdUnlock: (() -> Void)? = nil,
        onRequestExpand: (() -> Void)? = nil,
        onRouteCanExpandChanged: ((Bool) -> Void)? = nil,
        embeddedInSheet: Bool = false
    ) {
        self.bridge = bridge
        self._telemetryStore = ObservedObject(wrappedValue: bridge.telemetryStore)
        self.store = store
        self.keymapStore = keymapStore
        self.onRotateScreen = onRotateScreen
        self.onToggleSound = onToggleSound
        self.onToggleRelayReconnect = onToggleRelayReconnect
        self.onEnterPip = onEnterPip
        self.onExitPip = onExitPip
        self.onExitRemote = onExitRemote
        self.onCloseDrawer = onCloseDrawer
        self.onTriggerFaceIdUnlock = onTriggerFaceIdUnlock
        self.onRequestExpand = onRequestExpand
        self.onRouteCanExpandChanged = onRouteCanExpandChanged
        self.embeddedInSheet = embeddedInSheet
    }

    @State private var stack: [IOSDrawerRoute] = [.main]
    @State private var powerConfirmAction: String? = nil
    @State private var showHostUpdateConfirm = false
    @State private var showUnlockPwdAlert = false
    @State private var pwdDraft = ""
    @State private var showCreateProfileAlert = false
    @State private var newProfileNameDraft = ""
    @State private var mouseSliderMode: Int = 0
    @State private var showTouchModeInfo = false
    @State private var customBitrateDebounceTask: Task<Void, Never>? = nil

    private var current: IOSDrawerRoute { stack.last ?? .main }

    private func push(_ r: IOSDrawerRoute) {
        if let existingIdx = stack.firstIndex(of: r) {
            stack = Array(stack.prefix(existingIdx + 1))
            onRouteCanExpandChanged?(r.allowsExpandedHeight)
            return
        }
        onRouteCanExpandChanged?(r.allowsExpandedHeight)
        if r.allowsExpandedHeight {
            onRequestExpand?()
        }
        stack.append(r)
    }

    private func pop() {
        if stack.count > 1 {
            stack.removeLast()
            onRouteCanExpandChanged?(current.allowsExpandedHeight)
        } else {
            onCloseDrawer()
        }
    }

    @ViewBuilder
    private func pageView(for route: IOSDrawerRoute) -> some View {
        switch route {
        case .main:
            mainPage
        case .keymapProfiles:
            keymapProfilesPage
        case .keymapOther:
            keymapOtherPage
        case .quality:
            qualityPage
        case .screen:
            screenPage
        case .screenResolution:
            screenResolutionPage
        case .screenScale:
            screenScalePage
        case .peripherals:
            peripheralsPage
        case .security:
            securityPage
        case .securityPrivacy:
            securityPrivacyPage
        case .tools:
            toolsPage
        case .more:
            morePage
        case .moreNetwork:
            networkStatusPage
        case .moreAutoHide:
            autoHidePage
        case .moreBgKeepAlive:
            bgKeepAlivePage
        case .systemActions:
            systemActionsPage
        }
    }

    var body: some View {
        // Render only the active route inside an opaque container (no ZStack .id cross-fade)
        // so high-frequency 10Hz telemetry updates NEVER leave parent-page text bleeding through!
        Group {
            pageView(for: current)
                .frame(maxWidth: .infinity, maxHeight: .infinity)
                .background(embeddedInSheet ? RemotePalette.drawerBg.opacity(0.98) : RemotePalette.drawerBg)
                .transition(.identity)
        }
        .background(embeddedInSheet ? Color.clear : RemotePalette.drawerBg.opacity(0.97))
        .clipShape(RoundedRectangle(cornerRadius: embeddedInSheet ? 0 : 16, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: embeddedInSheet ? 0 : 16, style: .continuous)
                .strokeBorder(embeddedInSheet ? Color.clear : RemotePalette.border, lineWidth: 0.6)
        )
        .onAppear {
            onRouteCanExpandChanged?(current.allowsExpandedHeight)
        }
        .onChange(of: current) { next in
            onRouteCanExpandChanged?(next.allowsExpandedHeight)
        }
        .edgeSwipeBack(enabled: stack.count > 1) {
            pop()
        }
        .alert("确认\(powerConfirmAction ?? "")？", isPresented: Binding(
            get: { powerConfirmAction != nil },
            set: { if !$0 { powerConfirmAction = nil } }
        )) {
            Button("取消", role: .cancel) { powerConfirmAction = nil }
            Button("确认执行", role: .destructive) {
                if powerConfirmAction == "重启电脑" {
                    bridge.sendHostCommand(action: QLINK_HOST_ACTION_REBOOT, enabled: true)
                } else {
                    bridge.sendHostCommand(action: QLINK_HOST_ACTION_SHUTDOWN, enabled: true)
                }
                store.showTransientToast("已发送「\(powerConfirmAction ?? "")」指令")
                powerConfirmAction = nil
            }
        } message: {
            Text("该操作将直接下发至被控电脑立即执行，请确认无未保存文档。")
        }
        .alert("一键更新被控端？", isPresented: $showHostUpdateConfirm) {
            Button("取消", role: .cancel) {}
            Button("立即更新") {
                onCloseDrawer()
                store.startRemoteHostUpdate(bridge: bridge)
            }
        } message: {
            Text("被控电脑将从官方发布源下载并安装最新版 Qlink，期间画面将显示更新进度，完成后自动恢复连接。")
        }
        .alert("设置本地自动解锁密码", isPresented: $showUnlockPwdAlert) {
            SecureField("Windows 锁屏密码 / PIN", text: $pwdDraft)
            Button("保存") {
                store.autoUnlockPassword = pwdDraft
                store.autoUnlockEnabled = !pwdDraft.isEmpty
                store.persist()
            }
            Button("取消", role: .cancel) {
                if store.autoUnlockPassword.isEmpty {
                    store.autoUnlockEnabled = false
                }
            }
        } message: {
            Text("密码仅加密保存在本机，绝不会上传至云端。")
        }
        .alert("新建按键方案", isPresented: $showCreateProfileAlert) {
            TextField("例如：原神 / CS2 / 办公", text: $newProfileNameDraft)
            Button("创建并编辑") {
                _ = keymapStore.createProfile(name: newProfileNameDraft)
                newProfileNameDraft = ""
                onCloseDrawer()
                store.showKeymapEditor = true
            }
            Button("取消", role: .cancel) { newProfileNameDraft = "" }
        } message: {
            Text("创建后将自动进入沉浸式键位编辑画布，可自由添加摇杆、按键或应用预设模板。")
        }
        .ignoresSafeArea(.keyboard)
        .preferredColorScheme(.dark)
    }

    private static func bottomSafeScrollPadding() -> CGFloat {
        let scenes = UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }
        let win = scenes.flatMap { $0.windows }.first(where: { $0.isKeyWindow }) ?? scenes.first?.windows.first
        let inset = win?.safeAreaInsets.bottom ?? 0
        return inset + 24
    }

    // MARK: - Main Top-Level Console
    private var mainPage: some View {
        let isLanDirect = telemetryStore.telemetry.routeName.contains("局域网")
            || telemetryStore.telemetry.routeName.uppercased().contains("LAN")
        return ScrollView(showsIndicators: false) {
            VStack(alignment: .leading, spacing: 11) {
                // Top Traffic & Security Warning
                VStack(alignment: .leading, spacing: 5) {
                    HStack {
                        HStack(spacing: 6) {
                            Circle().fill(isLanDirect ? RemotePalette.onlineGreen : RemotePalette.textSecondary).frame(width: 6, height: 6)
                            Text(isLanDirect ? "本次局域网已传输" : "本次连接已使用数据流量")
                                .font(.system(size: 11.5))
                                .foregroundStyle(RemotePalette.textSecondary)
                        }
                        Spacer()
                        Text(store.formattedSessionDataMb(telemetryStore.telemetry.bytesRxTotal))
                            .font(.system(size: 11.5, weight: .medium))
                            .foregroundStyle(RemotePalette.textSecondary)
                    }
                    if store.privacyAttentionNeeded {
                        Button { push(.security) } label: {
                            HStack(spacing: 5) {
                                Image(systemName: "lock.shield.fill")
                                    .font(.system(size: 12))
                                Text("隐私安全状态需关注")
                                    .font(.system(size: 11.5, weight: .medium))
                            }
                            .foregroundStyle(RemotePalette.warningOrange)
                        }
                        .buttonStyle(.plain)
                    }
                }

                // Horizontal Refined Quick Tiles (compact in landscape so first 5 tiles including "仅观看" fit fully)
                let tileW: CGFloat = store.isLandscape ? 54 : 60
                let tileGap: CGFloat = store.isLandscape ? 5 : 7
                ScrollView(.horizontal, showsIndicators: false) {
                    HStack(spacing: tileGap) {
                        DrawerQuickTileButton(icon: "power", label: "退出远控", width: tileW, action: onExitRemote)
                        if !store.viewOnly {
                            DrawerQuickTileButton(icon: "eye.slash.circle", label: store.isLandscape ? "隐藏侧栏" : "隐藏底栏", width: tileW) {
                                var tx = Transaction()
                                tx.disablesAnimations = true
                                withTransaction(tx) {
                                    store.toolbarCollapsed = true
                                }
                                onCloseDrawer()
                            }
                        }
                        DrawerQuickTileButton(icon: "rectangle.portrait.rotate", label: "旋转屏幕", width: tileW, action: onRotateScreen)
                        DrawerQuickTileButton(
                            icon: store.soundEnabled ? "speaker.wave.2.fill" : "speaker.slash.fill",
                            label: "声音",
                            active: store.soundEnabled,
                            width: tileW,
                            action: onToggleSound
                        )
                        DrawerQuickTileButton(icon: "eye", label: "仅观看", active: store.viewOnly, width: tileW) {
                            store.viewOnly.toggle()
                        }
                        DrawerQuickTileButton(icon: "pip", label: "小窗模式", active: store.isPipMode, width: tileW) {
                            onCloseDrawer()
                            if store.isPipMode {
                                onExitPip()
                            } else {
                                onEnterPip()
                            }
                        }
                        if !store.viewOnly {
                            DrawerQuickTileButton(icon: "arrow.up.left.and.arrow.down.right", label: "全屏窗口", active: store.fullscreenWindowGuideActive, width: tileW) {
                                store.fullscreenWindowGuideActive.toggle()
                                onCloseDrawer()
                                store.showTransientToast(store.fullscreenWindowGuideActive ? "请点击需要全屏的窗口" : "已退出全屏窗口引导")
                            }
                            if store.quickSwitchScreenInTopBar {
                                DrawerQuickTileButton(icon: "display.2", label: "切换屏幕", width: tileW) {
                                    guard let active = store.confirmedResolutionDisplay(bridge: bridge),
                                          let receipt = bridge.hostResolutionReceipt,
                                          let currentPos = receipt.displays.firstIndex(where: { $0.index == active.index }) else {
                                        store.showTransientToast("屏幕信息尚未确认")
                                        return
                                    }
                                    guard receipt.displays.count > 1 else {
                                        store.showTransientToast("当前主机仅有 1 个显示器")
                                        return
                                    }
                                    let nextDisplay = receipt.displays[(currentPos + 1) % receipt.displays.count]
                                    store.switchDisplay(nextDisplay.index, bridge: bridge)
                                }
                                .disabled(store.superResPendingAction != nil)
                            }
                            if store.micQuickBarVisible {
                                DrawerQuickTileButton(icon: "mic.fill", label: "麦克风", active: store.micActive, width: tileW) {
                                    store.micActive.toggle()
                                    bridge.setMicCaptureEnabled(store.micActive && bridge.isConnected && !store.viewOnly)
                                }
                            }
                        }
                    }
                    .padding(.horizontal, 1)
                    .padding(.trailing, 20)
                }
                .overlay(alignment: .trailing) {
                    LinearGradient(
                        colors: [.clear, RemotePalette.drawerBg.opacity(0.95)],
                        startPoint: .leading,
                        endPoint: .trailing
                    )
                    .frame(width: 24)
                    .allowsHitTesting(false)
                }

                // Req 14 & Item 2: Removed redundant "操作" header; expand smoothly on interaction
                if !store.viewOnly {
                    // Keymap Toggle Card
                    VStack(spacing: 0) {
                        RemoteSwitchRowView(title: "启用按键映射", icon: "a.square", isOn: $store.keymapEnabled) { isOn in
                            if isOn { onRequestExpand?() }
                            store.persist()
                        }
                        if store.keymapEnabled {
                            RemoteRowDividerView()
                            RemoteNavRowView(title: "切换操控方案", subtitle: "当前方案：\(keymapStore.activeProfile.name)") {
                                push(.keymapProfiles)
                            }
                            RemoteRowDividerView()
                            RemoteNavRowView(title: "键位编辑") {
                                onCloseDrawer()
                                store.showKeymapEditor = true
                            }
                            RemoteRowDividerView()
                            RemoteNavRowView(title: "其他设置") {
                                push(.keymapOther)
                            }
                        }
                    }
                    .remoteCard()

                    // Touch / Mouse Pointer Card
                    VStack(spacing: 0) {
                        HStack(spacing: 7) {
                            RemoteSegmentedBarView(
                                options: [.init(0, "屏幕触控"), .init(1, "鼠标指针")],
                                selectedIndex: store.inputMode == .touch ? 0 : 1
                            ) { idx in
                                let nextMode: IOSControlInputMode = idx == 0 ? .touch : .mousePointer
                                store.inputMode = nextMode
                                if nextMode == .mousePointer {
                                    store.precisionPointerMode = false
                                    store.tabletTouchMode = false
                                }
                                store.persist()
                            }

                            Button {
                                showTouchModeInfo = true
                                store.triggerHapticSelection()
                            } label: {
                                Image(systemName: "exclamationmark.circle")
                                    .font(.system(size: 16.5, weight: .medium))
                                    .foregroundStyle(.white.opacity(0.76))
                                    .frame(width: 30, height: 30)
                                    .contentShape(Circle())
                            }
                            .buttonStyle(.plain)
                            .accessibilityLabel("操控模式说明")
                            .popover(isPresented: $showTouchModeInfo) {
                                touchModeInfoPopover
                            }
                        }
                        .padding(8)

                        RemoteRowDividerView()

                        if store.inputMode == .mousePointer {
                            RemoteSwitchRowView(title: "显示鼠标按键", isOn: $store.showMouseButtons) { _ in store.persist() }
                            RemoteRowDividerView()
                            let isOpacityMode = store.showMouseButtons && mouseSliderMode == 0
                            VStack(spacing: 8) {
                                HStack(spacing: 8) {
                                    Text(isOpacityMode ? "按键透明度" : "指针移动速度")
                                        .font(.system(size: 13.5, weight: .medium))
                                        .foregroundStyle(RemotePalette.textPrimary)
                                    if store.showMouseButtons {
                                        Button {
                                            mouseSliderMode = mouseSliderMode == 0 ? 1 : 0
                                            store.triggerHapticSelection()
                                        } label: {
                                            HStack(spacing: 3) {
                                                Image(systemName: "arrow.left.arrow.right")
                                                    .font(.system(size: 9.5, weight: .semibold))
                                                Text(isOpacityMode ? "指针速度" : "透明度")
                                                    .font(.system(size: 11, weight: .semibold))
                                            }
                                            .foregroundStyle(RemotePalette.primaryBlue)
                                            .padding(.horizontal, 8)
                                            .padding(.vertical, 3.5)
                                            .background(RemotePalette.primaryBlue.opacity(0.16), in: Capsule())
                                        }
                                        .buttonStyle(.plain)
                                    }
                                    Spacer()
                                    Text(isOpacityMode ? "\(Int(round(store.mouseButtonsOpacity * 100)))%" : String(format: "%.1fx", store.pointerSpeed))
                                        .font(.system(size: 12.5, weight: .medium).monospacedDigit())
                                        .foregroundStyle(RemotePalette.textSecondary)
                                }
                                HStack(spacing: 10) {
                                    if isOpacityMode {
                                        Slider(value: $store.mouseButtonsOpacity, in: 0.15...1.0)
                                            .tint(RemotePalette.primaryBlue)
                                            .onChange(of: store.mouseButtonsOpacity) { _ in store.persist() }
                                    } else {
                                        Slider(value: $store.pointerSpeed, in: 0.4...2.5)
                                            .tint(RemotePalette.primaryBlue)
                                            .onChange(of: store.pointerSpeed) { _ in store.persist() }
                                    }
                                    if store.showMouseButtons {
                                        Button {
                                            store.resetMouseButtonPositions()
                                            store.triggerHapticSelection()
                                            store.showTransientToast("已重置鼠标按键位置")
                                        } label: {
                                            HStack(spacing: 3) {
                                                Image(systemName: "arrow.counterclockwise")
                                                    .font(.system(size: 11, weight: .semibold))
                                                Text("重置位置")
                                                    .font(.system(size: 11.5, weight: .semibold))
                                            }
                                            .foregroundStyle(RemotePalette.primaryBlue)
                                            .padding(.horizontal, 10)
                                            .padding(.vertical, 6)
                                            .background(RemotePalette.primaryBlue.opacity(0.14), in: Capsule())
                                        }
                                        .buttonStyle(.plain)
                                    }
                                }
                            }
                            .padding(.horizontal, 11)
                            .padding(.vertical, 9)
                        } else {
                            RemoteSwitchRowView(
                                title: "平板触控模式",
                                isOn: $store.tabletTouchMode
                            ) { enabled in
                                if enabled {
                                    store.inputMode = .touch
                                    store.precisionPointerMode = false
                                }
                                store.persist()
                            }
                            RemoteRowDividerView()
                            RemoteSwitchRowView(
                                title: "精准指针",
                                isOn: $store.precisionPointerMode
                            ) { enabled in
                                if enabled {
                                    store.inputMode = .touch
                                    store.tabletTouchMode = false
                                    onRequestExpand?()
                                }
                                store.persist()
                            }
                            if store.precisionPointerMode {
                                RemoteRowDividerView()
                                RemoteSwitchRowView(title: "显示鼠标按键", isOn: $store.showMouseButtons) { _ in store.persist() }
                                if store.showMouseButtons {
                                    RemoteRowDividerView()
                                    VStack(spacing: 8) {
                                        HStack(spacing: 8) {
                                            Text("按键透明度")
                                                .font(.system(size: 13.5, weight: .medium))
                                                .foregroundStyle(RemotePalette.textPrimary)
                                            Spacer()
                                            Text("\(Int(round(store.mouseButtonsOpacity * 100)))%")
                                                .font(.system(size: 12.5, weight: .medium).monospacedDigit())
                                                .foregroundStyle(RemotePalette.textSecondary)
                                        }
                                        HStack(spacing: 10) {
                                            Slider(value: $store.mouseButtonsOpacity, in: 0.15...1.0)
                                                .tint(RemotePalette.primaryBlue)
                                                .onChange(of: store.mouseButtonsOpacity) { _ in store.persist() }
                                            Button {
                                                store.resetMouseButtonPositions()
                                                store.triggerHapticSelection()
                                                store.showTransientToast("已重置鼠标按键位置")
                                            } label: {
                                                HStack(spacing: 3) {
                                                    Image(systemName: "arrow.counterclockwise")
                                                        .font(.system(size: 11, weight: .semibold))
                                                    Text("重置位置")
                                                        .font(.system(size: 11.5, weight: .semibold))
                                                }
                                                .foregroundStyle(RemotePalette.primaryBlue)
                                                .padding(.horizontal, 10)
                                                .padding(.vertical, 6)
                                                .background(RemotePalette.primaryBlue.opacity(0.14), in: Capsule())
                                            }
                                            .buttonStyle(.plain)
                                        }
                                    }
                                    .padding(.horizontal, 11)
                                    .padding(.vertical, 9)
                                }
                            } else if !store.tabletTouchMode {
                                RemoteRowDividerView()
                                VStack(alignment: .leading, spacing: 7) {
                                    Text("单指长按动作")
                                        .font(.system(size: 13.5, weight: .medium))
                                        .foregroundStyle(RemotePalette.textPrimary)
                                    RemoteSegmentedBarView(
                                        options: [
                                            .init(0, IOSDirectTouchLongPressAction.leftDrag.label),
                                            .init(1, IOSDirectTouchLongPressAction.rightClick.label),
                                        ],
                                        selectedIndex: store.directTouchLongPressAction == .leftDrag ? 0 : 1,
                                        height: 30
                                    ) { idx in
                                        store.directTouchLongPressAction = (idx == 0) ? .leftDrag : .rightClick
                                        store.triggerHapticSelection()
                                        store.persist()
                                    }
                                }
                                .padding(.horizontal, 11)
                                .padding(.vertical, 9)
                            }
                            RemoteRowDividerView()
                            RemoteSwitchRowView(title: "显示虚拟光标", isOn: $store.virtualMouseInTouch) { _ in store.persist() }
                        }
                    }
                    .remoteCard()
                } else {
                    Text("当前为仅观看模式，关闭上方「仅观看」可恢复操控。")
                        .font(.system(size: 11.5))
                        .foregroundStyle(RemotePalette.textSecondary)
                        .padding(.vertical, 2)
                }

                // Secondary Settings Entries
                VStack(spacing: 0) {
                    RemoteNavRowView(title: "画质", icon: "photo.tv") { push(.quality) }
                    RemoteRowDividerView()
                    RemoteNavRowView(title: "屏幕", icon: "display") { push(.screen) }
                    if !store.viewOnly {
                        RemoteRowDividerView()
                        RemoteNavRowView(title: "外设", icon: "gamecontroller") { push(.peripherals) }
                        RemoteRowDividerView()
                        RemoteNavRowView(
                            title: "安全",
                            icon: "checkmark.shield",
                            highlightColor: store.privacyAttentionNeeded ? RemotePalette.warningOrange : nil
                        ) { push(.security) }
                        RemoteRowDividerView()
                        RemoteNavRowView(title: "工具", icon: "wrench.and.screwdriver") { push(.tools) }
                    }
                    RemoteRowDividerView()
                    RemoteNavRowView(title: "更多", icon: "square.grid.2x2") { push(.more) }
                }
                .remoteCard()

                if !store.viewOnly {
                    VStack(spacing: 0) {
                        RemoteNavRowView(title: "系统快捷操作", icon: "square.grid.2x2.fill") { push(.systemActions) }
                    }
                    .remoteCard()
                }
            }
            .padding(10)
            .padding(.bottom, Self.bottomSafeScrollPadding())
        }
        .modifier(DrawerScrollEdgeFadeModifier(fadeHeight: 6))
    }

    // MARK: - Keymap Profiles & Other Settings
    private var keymapProfilesPage: some View {
        VStack(spacing: 0) {
            RemoteDrawerHeaderView(title: "切换操控方案", onBack: pop) {
                Button {
                    newProfileNameDraft = ""
                    showCreateProfileAlert = true
                } label: {
                    Text("+ 新建")
                        .font(.system(size: 11.5, weight: .semibold))
                        .foregroundStyle(.white)
                        .padding(.horizontal, 10)
                        .padding(.vertical, 5)
                        .background(RemotePalette.primaryBlue, in: Capsule())
                }
                .buttonStyle(.plain)
            }
            ScrollView {
                VStack(spacing: 10) {
                    VStack(spacing: 0) {
                        ForEach(Array(keymapStore.profiles.enumerated()), id: \.element.id) { idx, p in
                            let sel = p.id == keymapStore.activeProfileId
                            HStack(spacing: 8) {
                                Button {
                                    keymapStore.selectProfile(p.id)
                                    pop()
                                } label: {
                                    HStack {
                                        VStack(alignment: .leading, spacing: 2) {
                                            Text(p.name).font(.system(size: 14, weight: .medium)).foregroundStyle(.white)
                                            Text("\(p.widgets.count) 个虚拟控件 · 3D视角\(p.camera3D.enabled ? "开" : "关")")
                                                .font(.system(size: 11))
                                                .foregroundStyle(Color.white.opacity(0.75))
                                        }
                                        Spacer()
                                        if sel { Image(systemName: "checkmark").foregroundStyle(.white) }
                                    }
                                    .contentShape(Rectangle())
                                }
                                .buttonStyle(.plain)

                                Button {
                                    keymapStore.selectProfile(p.id)
                                    onCloseDrawer()
                                    store.showKeymapEditor = true
                                } label: {
                                    Image(systemName: "pencil")
                                        .font(.system(size: 12, weight: .semibold))
                                        .foregroundStyle(.white)
                                        .frame(width: 28, height: 28)
                                        .background(Color.white.opacity(sel ? 0.22 : 0.10), in: Circle())
                                }
                                .buttonStyle(.plain)

                                if keymapStore.profiles.count > 1 {
                                    Button {
                                        keymapStore.deleteProfile(p.id)
                                    } label: {
                                        Image(systemName: "trash")
                                            .font(.system(size: 11.5, weight: .semibold))
                                            .foregroundStyle(sel ? Color.white.opacity(0.9) : RemotePalette.dangerRed)
                                            .frame(width: 28, height: 28)
                                            .background(Color.white.opacity(0.08), in: Circle())
                                    }
                                    .buttonStyle(.plain)
                                }
                            }
                            .padding(.horizontal, 12)
                            .padding(.vertical, 11)
                            .background(sel ? RemotePalette.primaryBlue : Color.clear)

                            if idx < keymapStore.profiles.count - 1 { RemoteRowDividerView() }
                        }
                    }
                    .remoteCard()

                    HStack(spacing: 8) {
                        Button {
                            keymapStore.duplicateProfile(keymapStore.activeProfileId)
                            store.showTransientToast("已复制当前方案")
                        } label: {
                            Text("复制当前方案")
                                .font(.system(size: 12, weight: .medium))
                                .foregroundStyle(.white)
                                .frame(maxWidth: .infinity)
                                .padding(.vertical, 9)
                                .remoteCard()
                        }
                        .buttonStyle(.plain)

                        Button {
                            keymapStore.resetDefaults()
                            store.showTransientToast("已恢复内置 FPS / MMO / 办公预设")
                        } label: {
                            Text("恢复默认预设")
                                .font(.system(size: 12, weight: .medium))
                                .foregroundStyle(RemotePalette.textSecondary)
                                .frame(maxWidth: .infinity)
                                .padding(.vertical, 9)
                                .remoteCard()
                        }
                        .buttonStyle(.plain)
                    }
                }
                .padding(14)
            }
        }
    }

    private var keymapOtherPage: some View {
        VStack(spacing: 0) {
            RemoteDrawerHeaderView(title: "其他设置", onBack: pop)
            ScrollView {
                VStack(spacing: 10) {
                    RemoteSectionHeader(title: "基础设置")
                    VStack(spacing: 0) {
                        RemoteSliderRowView(title: "按键透明度", value: $store.keymapOpacity, range: 0.15...1.0, valueLabel: "\(Int(round(store.keymapOpacity * 100)))%") { store.persist() }
                        RemoteRowDividerView()
                        RemoteSliderRowView(title: "按键放大", value: $store.keymapScale, range: 0.7...1.4, valueLabel: "\(Int(store.keymapScale * 100))%") { store.persist() }
                        RemoteRowDividerView()
                        RemoteSliderRowView(title: "镜头灵敏度", value: $store.cameraSensitivity, range: 0.3...2.5, valueLabel: String(format: "%.1fx", store.cameraSensitivity)) { store.persist() }
                        RemoteRowDividerView()
                        RemoteSwitchRowView(title: "双指缩放", isOn: $store.pinchZoomEnabled) { _ in store.persist() }
                    }
                    .remoteCard()

                    RemoteSectionHeader(title: "操作反馈")
                    VStack(spacing: 0) {
                        RemoteSwitchRowView(title: "点击按键时震动", isOn: $store.keyClickHaptic) { _ in store.persist() }
                        RemoteRowDividerView()
                        RemoteSwitchRowView(title: "模拟手柄震动反馈", isOn: $store.gamepadRumbleHaptic) { _ in store.persist() }
                    }
                    .remoteCard()
                }
                .padding(14)
            }
        }
    }

    // MARK: - Quality Page
    private var qualityPage: some View {
        #if os(iOS)
        let hwMaxFps = Int(UIScreen.main.maximumFramesPerSecond)
        let fpsList = hwMaxFps >= 120 ? [30, 60, 90, 120] : [30, 60]
        #else
        let fpsList = [30, 60, 90, 144]
        #endif
        let selectedFpsIdx = fpsList.firstIndex(of: store.targetFps)
            ?? fpsList.lastIndex(where: { $0 <= store.targetFps })
            ?? 0
        let curDisp = store.confirmedResolutionDisplay(bridge: bridge)
        let hostRefreshHz = Int(curDisp?.refresh_hz ?? 0)
        let hasFpsAboveHostRefresh = hostRefreshHz > 0 && fpsList.contains(where: { $0 > hostRefreshHz })
        let isLanDirect = telemetryStore.telemetry.routeName.contains("局域网")
            || telemetryStore.telemetry.routeName.uppercased().contains("LAN")
        return VStack(spacing: 0) {
            RemoteDrawerHeaderView(title: "画质", onBack: pop)
            ScrollView {
                VStack(alignment: .leading, spacing: 12) {
                    if let curDisp {
                        let hzLabel = curDisp.refresh_hz > 0 ? "\(String(curDisp.refresh_hz))Hz" : "60Hz"
                        let liveW = telemetryStore.telemetry.activeWidth >= 320 ? telemetryStore.telemetry.activeWidth : curDisp.width
                        let liveH = telemetryStore.telemetry.activeHeight >= 240 ? telemetryStore.telemetry.activeHeight : curDisp.height
                        HStack(spacing: 6) {
                            Image(systemName: "display")
                                .font(.system(size: 11.5))
                                .foregroundStyle(RemotePalette.textSecondary)
                            Text("当前流：\(String(liveW))×\(String(liveH)) · 屏 \(hzLabel)")
                                .font(.system(size: 11))
                                .foregroundStyle(RemotePalette.textSecondary)
                                .fixedSize(horizontal: false, vertical: true)
                        }
                        .padding(.horizontal, 4)
                    }

                    HStack(spacing: 6) {
                        RemoteSectionHeader(title: "帧率与画面")
                        if hasFpsAboveHostRefresh {
                            Spacer()
                            Text("当前屏上限 \(hostRefreshHz)Hz")
                                .font(.system(size: 10, weight: .medium))
                                .foregroundStyle(RemotePalette.warningOrange.opacity(0.9))
                                .padding(.horizontal, 6)
                                .padding(.vertical, 2)
                                .background(RemotePalette.warningOrange.opacity(0.14), in: Capsule())
                        }
                    }
                    RemoteSegmentedBarView(
                        options: fpsList.enumerated().map { idx, fps in
                            let exceedsHost = hostRefreshHz > 0 && fps > hostRefreshHz
                            return .init(idx, "\(fps)帧", nil, dimmed: exceedsHost)
                        },
                        selectedIndex: selectedFpsIdx
                    ) { idx in
                        let chosenFps = fpsList[idx]
                        store.targetFps = chosenFps
                        store.pushQuality(to: bridge)
                    }

                    VStack(spacing: 8) {
                        RemoteSegmentedBarView(
                            options: [.init(0, "预设画质"), .init(1, "自定义码率")],
                            selectedIndex: store.customBitrateMode ? 1 : 0
                        ) { idx in
                            store.customBitrateMode = (idx == 1)
                            store.pushQuality(to: bridge)
                        }

                        if !store.customBitrateMode {
                            RemoteSegmentedBarView(
                                options: IOSQualityPreset.allCases.map { .init($0.rawValue, $0.label, $0.subLabel) },
                                selectedIndex: store.qualityPreset.rawValue,
                                height: 48
                            ) { idx in
                                store.qualityPreset = IOSQualityPreset(rawValue: idx) ?? .auto
                                store.pushQuality(to: bridge)
                            }
                        } else {
                            RemoteSliderRowView(
                                title: "峰值码率",
                                value: $store.customBitrateKbps,
                                range: 2000...60000,
                                valueLabel: "\(String(Int(store.customBitrateKbps))) Kbps"
                            ) {
                                customBitrateDebounceTask?.cancel()
                                store.pushQuality(to: bridge)
                            }
                            .onChange(of: store.customBitrateKbps) { _ in
                                customBitrateDebounceTask?.cancel()
                                customBitrateDebounceTask = Task { @MainActor in
                                    try? await Task.sleep(nanoseconds: 250_000_000)
                                    guard !Task.isCancelled else { return }
                                    store.pushQuality(to: bridge)
                                }
                            }
                        }
                    }
                    .padding(6)
                    .remoteCard()

                    Text(
                        isLanDirect
                            ? "局域网直连（不消耗蜂窝流量） · \(store.formattedEstimatedUsage(liveKbps: telemetryStore.telemetry.kbps))"
                            : "使用流量时，预估消耗：\(store.formattedEstimatedUsage(liveKbps: telemetryStore.telemetry.kbps))"
                    )
                        .font(.system(size: 12))
                        .foregroundStyle(isLanDirect ? RemotePalette.textMuted : RemotePalette.textSecondary)
                        .padding(.leading, 4)

                    HStack(spacing: 6) {
                        Image(systemName: "info.circle")
                            .font(.system(size: 12))
                            .foregroundStyle(RemotePalette.textSecondary)
                        let activeCodec = telemetryStore.telemetry.codecName.trimmingCharacters(in: .whitespacesAndNewlines)
                        Text("硬件解码：\(activeCodec.isEmpty ? "H.264 / HEVC" : activeCodec) 4:2:0")
                            .font(.system(size: 11.5))
                            .foregroundStyle(RemotePalette.textSecondary)
                            .lineLimit(1)
                        Spacer(minLength: 4)
                    }
                    .padding(.horizontal, 4)

                    // Unified Super-Resolution Bar (authoritative Host state + loading spinner)
                    let activeSrTier = store.activeSuperResTierLabel(bridge: bridge)
                    let isSrActive = activeSrTier != nil
                    let isNativeConfirmed = store.isNativeResolutionConfirmed(bridge: bridge)
                    let srBusy = store.superResPendingAction != nil || !bridge.isConnected || !bridge.hasFirstVideoFrame
                    VStack(alignment: .leading, spacing: 8) {
                        HStack(spacing: 6) {
                            Image(systemName: "sparkles")
                                .font(.system(size: 12, weight: .semibold))
                                .foregroundStyle(isSrActive ? RemotePalette.primaryBlue : RemotePalette.textSecondary)
                            Text("GPU 超分")
                                .font(.system(size: 12.5, weight: .semibold))
                                .foregroundStyle(.white)
                            Spacer()
                            if let loading = store.superResLoadingLabel {
                                HStack(spacing: 5) {
                                    ProgressView()
                                        .controlSize(.mini)
                                        .tint(.white)
                                    Text(loading)
                                        .font(.system(size: 10.5, weight: .medium))
                                        .foregroundStyle(Color.white.opacity(0.85))
                                }
                            } else if let tier = activeSrTier {
                                Text("已开启 \(tier)")
                                    .font(.system(size: 10.5, weight: .semibold))
                                    .foregroundStyle(RemotePalette.primaryBlue)
                            } else {
                                Text(isNativeConfirmed ? "原生输出" : "未确认")
                                    .font(.system(size: 10.5))
                                    .foregroundStyle(RemotePalette.textSecondary)
                            }
                        }
                        HStack(spacing: 7) {
                            superResOptionPill(
                                title: "原生",
                                active: isNativeConfirmed,
                                loading: store.superResPendingAction == "off",
                                disabled: srBusy
                            ) {
                                store.requestSuperRes("off", bridge: bridge)
                            }
                            superResOptionPill(
                                title: "2K 超分",
                                active: activeSrTier == "2K",
                                loading: store.superResPendingAction == "2k",
                                disabled: srBusy
                            ) {
                                store.requestSuperRes(activeSrTier == "2K" ? "off" : "2k", bridge: bridge)
                            }
                            superResOptionPill(
                                title: "4K 超分",
                                active: activeSrTier == "4K",
                                loading: store.superResPendingAction == "4k",
                                disabled: srBusy
                            ) {
                                store.requestSuperRes(activeSrTier == "4K" ? "off" : "4k", bridge: bridge)
                            }
                        }
                    }
                    .padding(10)
                    .remoteCard()

                    VStack(spacing: 0) {
                        RemoteSwitchRowView(
                            title: "使用中转改善网络",
                            icon: "arrow.left.arrow.right.circle",
                            subtitle: store.allowPureRelay
                                ? "借助中转优化弱网与穿透，仅本次生效"
                                : "弱网时开启中转辅助优化，支持不断线热切换",
                            isOn: $store.forceRelayBoost
                        ) { enabled in
                            if bridge.isConnected && !telemetryStore.telemetry.isRelayOnly && !store.allowPureRelay {
                                bridge.sendHostCommand(
                                    action: 0,
                                    enabled: enabled,
                                    arg: enabled ? "assist:on" : "assist:off"
                                )
                                store.showTransientToast(
                                    enabled ? "已开启中转辅助优化（不断线）" : "已关闭中转辅助优化（纯 P2P 直连）"
                                )
                            } else {
                                onToggleRelayReconnect(enabled)
                            }
                        }
                    }
                    .remoteCard()
                }
                .padding(14)
                .padding(.bottom, Self.bottomSafeScrollPadding())
            }
        }
    }

    // MARK: - Screen + Resolution + Scale
    private var screenPage: some View {
        let activeDisp = store.confirmedResolutionDisplay(bridge: bridge)
        let displays = activeDisp != nil ? (bridge.hostResolutionReceipt?.displays ?? []) : []
        let activeSpecStr = activeDisp.map { "\($0.width)×\($0.height)" } ?? "—"
        let activeHzStr = activeDisp.flatMap { $0.refresh_hz > 0 ? "\($0.refresh_hz)Hz" : nil } ?? "—"
        let switchBusy = store.superResPendingAction != nil || !bridge.isConnected || !bridge.hasFirstVideoFrame

        return VStack(spacing: 0) {
            RemoteDrawerHeaderView(title: "屏幕", onBack: pop)
            ScrollView {
                VStack(alignment: .leading, spacing: 12) {
                    RemoteSectionHeader(title: "多显示屏管理")
                    VStack(spacing: 0) {
                        ForEach(displays) { disp in
                            let sel = disp.index == activeDisp?.index
                            let dSpec = disp.width > 0 && disp.height > 0 ? "\(disp.width)×\(disp.height)" : "—"
                            let dHz = disp.refresh_hz > 0 ? "\(disp.refresh_hz)Hz" : "—"
                            Button {
                                store.switchDisplay(disp.index, bridge: bridge)
                            } label: {
                                HStack(spacing: 8) {
                                    ZStack {
                                        Circle()
                                            .fill(sel ? RemotePalette.primaryBlue : Color.white.opacity(0.16))
                                            .frame(width: 14, height: 14)
                                        if sel { Circle().fill(Color.white).frame(width: 5, height: 5) }
                                    }
                                    Text(disp.friendly_name)
                                        .font(.system(size: 13.5, weight: .medium))
                                        .foregroundStyle(.white)
                                        .lineLimit(1)
                                    Spacer(minLength: 4)
                                    Text("\(dSpec) · \(dHz)")
                                        .font(.system(size: 11, design: .monospaced))
                                        .foregroundStyle(RemotePalette.textSecondary)
                                        .lineLimit(1)
                                }
                                .padding(.horizontal, 12)
                                .padding(.vertical, 11)
                                .background(sel ? Color.white.opacity(0.08) : Color.clear)
                            }
                            .buttonStyle(.plain)
                            .disabled(switchBusy)
                            RemoteRowDividerView()
                        }
                        RemoteNavRowView(
                            title: "编码缩放",
                            subtitle: "不改主机物理屏与刷新率",
                            valueText: "\(String(store.selectedScalePct))%"
                        ) { push(.screenScale) }
                        RemoteRowDividerView()
                        RemoteNavRowView(
                            title: "物理分辨率",
                            subtitle: "切换主机显示器分辨率",
                            valueText: "\(activeSpecStr) · \(activeHzStr)"
                        ) { push(.screenResolution) }
                    }
                    .remoteCard()

                    VStack(spacing: 0) {
                        RemoteSwitchRowView(
                            title: "快速切换屏幕",
                            icon: "rectangle.2.swap",
                            subtitle: "在操作抽屉快捷栏显示切屏按钮",
                            isOn: $store.quickSwitchScreenInTopBar
                        ) { _ in store.persist() }
                    }
                    .remoteCard()

                    VStack(spacing: 0) {
                        RemoteSwitchRowView(
                            title: "自适应防遮挡",
                            icon: "iphone.landscape",
                            subtitle: "按需避开灵动岛",
                            isOn: $store.adaptiveNotchAvoidance
                        ) { _ in store.persist() }
                    }
                    .remoteCard()
                }
                .padding(14)
                .padding(.bottom, Self.bottomSafeScrollPadding())
            }
            .modifier(DrawerScrollEdgeFadeModifier(fadeHeight: 6))
        }
    }

    private var screenResolutionPage: some View {
        // The current physical display and encoded stream are different quantities. Never
        // guess a display index, EDID mode or 1080p when no current Host receipt exists.
        let activeDisp = store.confirmedResolutionDisplay(bridge: bridge)
        let nativePhysical = activeDisp?.is_virtual == false ? activeDisp : nil
        let hostNativeW = nativePhysical?.native_width.map { Int($0) } ?? 0
        let hostNativeH = nativePhysical?.native_height.map { Int($0) } ?? 0
        let nativeLabel = hostNativeW > 0 && hostNativeH > 0 ? "\(hostNativeW)×\(hostNativeH)" : "—"
        let isNativeActive = store.isNativeResolutionConfirmed(bridge: bridge)
        let activeSrTier = store.activeSuperResTierLabel(bridge: bridge)
        let srBusy = store.superResPendingAction != nil || !bridge.isConnected || !bridge.hasFirstVideoFrame
        let reportedModes: [(String, String, Int, Int, String?)] = (activeDisp?.supported_modes ?? []).compactMap { m in
            let parts = m.split(separator: "x")
            guard parts.count == 2, let w = Int(parts[0]), let h = Int(parts[1]), w > 0, h > 0,
                  UInt32(exactly: w) != nil, UInt32(exactly: h) != nil else { return nil }
            return (m, "\(w) × \(h)", w, h, nil)
        }
        let hostModes: [(String, String, Int, Int, String?)] = {
            var list: [(String, String, Int, Int, String?)] = reportedModes.isEmpty ? [
                ("1920x1080", "1920 × 1080", 1920, 1080, nil),
                ("1680x1050", "1680 × 1050", 1680, 1050, nil),
                ("1600x900", "1600 × 900", 1600, 900, nil),
                ("1280x720", "1280 × 720", 1280, 720, nil),
            ] : reportedModes
            // Extra SR tiers remain available as requests, not fabricated host EDID modes.
            if !list.contains(where: { $0.2 == 2560 && $0.3 == 1440 }) {
                list.insert(("2560x1440", "2560 × 1440 · 2K 超分", 2560, 1440, "2k"), at: 0)
            }
            if !list.contains(where: { $0.2 == 3840 && $0.3 == 2160 }) {
                list.insert(("3840x2160", "3840 × 2160 · 4K 超分", 3840, 2160, "4k"), at: 0)
            }
            return list
        }()
        let hasActiveTierRow = activeSrTier != nil && hostModes.contains { $0.4?.uppercased() == activeSrTier }

        return VStack(spacing: 0) {
            RemoteDrawerHeaderView(title: "屏幕分辨率", onBack: pop)
            ScrollView {
                VStack(alignment: .leading, spacing: 10) {
                    VStack(spacing: 0) {
                        Button {
                            store.applyResolution(spec: "FOLLOW_HOST", width: hostNativeW, height: hostNativeH, bridge: bridge)
                            pop()
                        } label: {
                            HStack(spacing: 8) {
                                Text("恢复被控端原生")
                                    .font(.system(size: 13.5, weight: .medium))
                                    .foregroundStyle(.white)
                                    .lineLimit(1)
                                Spacer(minLength: 4)
                                Text(nativeLabel)
                                    .font(.system(size: 12, design: .monospaced))
                                    .foregroundStyle(isNativeActive ? Color.white.opacity(0.92) : RemotePalette.textSecondary)
                                    .lineLimit(1)
                                if isNativeActive {
                                    Image(systemName: "checkmark")
                                        .font(.system(size: 12, weight: .semibold))
                                        .foregroundStyle(.white)
                                }
                            }
                            .padding(.horizontal, 12)
                            .padding(.vertical, 12)
                            .background(isNativeActive ? RemotePalette.primaryBlue : Color.clear)
                        }
                        .buttonStyle(.plain)
                        .disabled(srBusy)
                    }
                    .remoteCard()

                    RemoteSectionHeader(title: reportedModes.isEmpty ? "可尝试模式" : "主机显示模式")
                    VStack(spacing: 0) {
                        ForEach(Array(hostModes.enumerated()), id: \.offset) { idx, it in
                            let modeSelected = it.4.map { activeSrTier == $0.uppercased() } ?? (
                                !hasActiveTierRow
                                    && activeDisp.map { Int($0.width) == it.2 && Int($0.height) == it.3 } == true
                            )
                            Button {
                                if let tier = it.4 {
                                    store.requestSuperRes(tier, bridge: bridge)
                                } else {
                                    store.applyResolution(spec: it.0, width: it.2, height: it.3, bridge: bridge)
                                }
                                pop()
                            } label: {
                                HStack {
                                    Text(it.1)
                                        .font(.system(size: 13.5, design: .monospaced))
                                        .foregroundStyle(.white)
                                        .lineLimit(1)
                                    Spacer()
                                    if modeSelected {
                                        Image(systemName: "checkmark")
                                            .font(.system(size: 12, weight: .semibold))
                                            .foregroundStyle(.white)
                                    }
                                }
                                .padding(.horizontal, 12)
                                .padding(.vertical, 11.5)
                                .background(modeSelected ? RemotePalette.primaryBlue : Color.clear)
                            }
                            .buttonStyle(.plain)
                            .disabled(srBusy || (it.4 == nil && activeDisp == nil))
                            if idx < hostModes.count - 1 { RemoteRowDividerView() }
                        }
                    }
                    .remoteCard()
                }
                .padding(14)
                .padding(.bottom, Self.bottomSafeScrollPadding())
            }
        }
    }

    private var screenScalePage: some View {
        let items = [(100, "100% (原生清晰)"), (85, "85% (均衡省流)"), (75, "75% (流畅优先)"), (50, "50% (弱网极速)")]
        return VStack(spacing: 0) {
            RemoteDrawerHeaderView(title: "编码画面缩放", onBack: pop)
            ScrollView {
                VStack(spacing: 0) {
                    ForEach(Array(items.enumerated()), id: \.offset) { idx, it in
                        let sel = store.selectedScalePct == it.0
                        Button {
                            store.selectedScalePct = it.0
                            store.pushQuality(to: bridge)
                            store.showTransientToast("已同步画面缩放 \(it.0)%")
                            pop()
                        } label: {
                            HStack {
                                Text(it.1).font(.system(size: 13.5)).foregroundStyle(.white)
                                Spacer()
                                if sel { Image(systemName: "checkmark").foregroundStyle(.white) }
                            }
                            .padding(.horizontal, 12)
                            .padding(.vertical, 11)
                            .background(sel ? RemotePalette.primaryBlue : Color.clear)
                        }
                        .buttonStyle(.plain)
                        if idx < items.count - 1 { RemoteRowDividerView() }
                    }
                }
                .remoteCard()
                .padding(12)
            }
        }
    }

    // MARK: - Peripherals
    private var peripheralsPage: some View {
        let kbDisplay: String = {
            if store.connectedKeyboardName != "无" { return store.connectedKeyboardName }
            if store.externalKeyboardIsCompositeMouse { return "未连接（已过滤鼠标复合键）" }
            return "未连接"
        }()
        let mouseConnected = store.connectedMouseName != "无"
        let mouseModeIdx: Int = {
            switch store.externalMouseMode {
            case .autoDesktopAbsolute: return 0
            case .gameRelativeLocked: return 1
            case .disabled: return 2
            }
        }()

        return VStack(spacing: 0) {
            RemoteDrawerHeaderView(title: "外设", onBack: pop)
            ScrollView {
                VStack(spacing: 10) {
                    VStack(spacing: 0) {
                        peripheralStatusRow(
                            icon: "gamecontroller",
                            title: "蓝牙手柄",
                            value: store.connectedGamepadCount > 0 ? "已连接 \(store.connectedGamepadCount) 个" : "未连接",
                            hint: "连接 Xbox / PS / MFi 手柄后自动直通电脑"
                        )
                        RemoteRowDividerView()
                        peripheralStatusRow(
                            icon: "keyboard",
                            title: "外接键盘",
                            value: kbDisplay,
                            hint: store.externalKeyboardIsCompositeMouse
                                ? "已自动忽略蓝牙鼠标自带的复合键盘接口；按下真实实体键盘任意键会自动激活"
                                : "连接蓝牙或有线键盘后自动直通键码"
                        )
                        RemoteRowDividerView()
                        peripheralStatusRow(
                            icon: "computermouse",
                            title: "外接鼠标",
                            value: mouseConnected ? store.connectedMouseName : "未连接",
                            hint: store.externalMouseRuntimeDetail.isEmpty
                                ? "连接蓝牙鼠标或妙控板后自动零偏移直通，触控虚拟光标随时可用"
                                : store.externalMouseRuntimeDetail
                        )
                    }
                    .remoteCard()

                    VStack(spacing: 0) {
                        VStack(alignment: .leading, spacing: 7) {
                            Text("外接鼠标模式")
                                .font(.system(size: 13.5, weight: .medium))
                                .foregroundStyle(RemotePalette.textPrimary)
                            RemoteSegmentedBarView(
                                options: [
                                    .init(0, IOSExternalMouseMode.autoDesktopAbsolute.label),
                                    .init(1, IOSExternalMouseMode.gameRelativeLocked.label),
                                    .init(2, IOSExternalMouseMode.disabled.label),
                                ],
                                selectedIndex: mouseModeIdx,
                                height: 30
                            ) { idx in
                                let modes: [IOSExternalMouseMode] = [.autoDesktopAbsolute, .gameRelativeLocked, .disabled]
                                store.externalMouseMode = modes[min(modes.count - 1, max(0, idx))]
                                store.persist()
                            }
                            Text(store.externalMouseRuntimeDetail.isEmpty
                                 ? store.externalMouseMode.description
                                 : store.externalMouseRuntimeDetail)
                                .font(.system(size: 10.5))
                                .foregroundStyle(RemotePalette.textSecondary)
                                .fixedSize(horizontal: false, vertical: true)
                        }
                        .padding(.horizontal, 11)
                        .padding(.vertical, 9)

                        RemoteRowDividerView()

                        RemoteSwitchRowView(
                            title: "外接键盘直通",
                            icon: "keyboard.badge.ellipsis",
                            subtitle: "关闭后仅使用虚拟键盘与系统输入法",
                            isOn: $store.externalKeyboardEnabled
                        ) { _ in store.persist() }
                    }
                    .remoteCard()

                    VStack(spacing: 0) {
                        RemoteSwitchRowView(
                            title: "实时麦克风传声",
                            icon: "mic.fill",
                            subtitle: "将手机麦克风实时传至电脑",
                            isOn: $store.micActive
                        ) { enabled in
                            bridge.setMicCaptureEnabled(enabled && bridge.isConnected && !store.viewOnly)
                        }
                        RemoteRowDividerView()
                        RemoteSwitchRowView(
                            title: "快捷栏显示麦克风",
                            icon: "mic",
                            isOn: $store.micQuickBarVisible
                        ) { _ in store.persist() }
                    }
                    .remoteCard()
                }
                .padding(12)
                .padding(.bottom, Self.bottomSafeScrollPadding())
            }
        }
    }

    private func peripheralStatusRow(icon: String, title: String, value: String, hint: String) -> some View {
        let isDisconnected = value.hasPrefix("未连接")
        return Button {
            store.showTransientToast(hint)
        } label: {
            HStack(spacing: 9) {
                Image(systemName: icon)
                    .font(.system(size: 14.5, weight: .medium))
                    .foregroundStyle(.white)
                    .frame(width: 19)
                Text(title)
                    .font(.system(size: 13, weight: .medium))
                    .foregroundStyle(.white)
                Spacer()
                Text(value)
                    .font(.system(size: 12))
                    .foregroundStyle(isDisconnected ? RemotePalette.textSecondary : RemotePalette.onlineGreen)
                    .lineLimit(1)
            }
            .padding(.horizontal, 11)
            .padding(.vertical, 10)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
    }

    // MARK: - Security & Privacy Mode
    private var securityPage: some View {
        VStack(spacing: 0) {
            RemoteDrawerHeaderView(title: "安全", onBack: pop)
            ScrollView {
                VStack(spacing: 10) {
                    VStack(spacing: 0) {
                        RemoteSwitchRowView(
                            title: "自动解锁被控端",
                            icon: "lock.open",
                            subtitle: "锁屏时经面容 ID / 锁屏密码验证后自动解锁，密码仅存本机",
                            linkTitle: store.autoUnlockPassword.isEmpty ? "设置密码" : "修改密码",
                            onLinkTap: {
                                if store.autoUnlockPassword.isEmpty {
                                    pwdDraft = ""
                                    showUnlockPwdAlert = true
                                } else {
                                    authenticateWithDeviceOwner(reason: "验证身份以修改自动解锁密码") { ok, _ in
                                        if ok {
                                            pwdDraft = store.autoUnlockPassword
                                            showUnlockPwdAlert = true
                                        } else {
                                            store.showTransientToast("身份验证未通过")
                                        }
                                    }
                                }
                            },
                            isOn: $store.autoUnlockEnabled
                        ) { enabled in
                            if enabled && store.autoUnlockPassword.isEmpty {
                                pwdDraft = ""
                                showUnlockPwdAlert = true
                            } else {
                                store.persist()
                            }
                        }

                        if !store.autoUnlockPassword.isEmpty {
                            RemoteRowDividerView()
                            RemoteNavRowView(
                                title: "立即解锁",
                                icon: "faceid",
                                subtitle: bridge.hostSessionLocked ? "检测到被控端已锁屏，验证身份后自动解锁" : "验证面容 ID 或设备密码后发送解锁指令",
                                valueText: bridge.hostSessionLocked ? "已锁屏" : "可触发",
                                highlightColor: RemotePalette.primaryBlue
                            ) {
                                guard bridge.isConnected else {
                                    store.showTransientToast("尚未连接被控电脑")
                                    return
                                }
                                guard !store.viewOnly else {
                                    store.showTransientToast("仅观看模式下无法执行解锁")
                                    return
                                }
                                guard bridge.hostRunningAsSystem else {
                                    store.showTransientToast("被控端未以系统服务运行，无法操作 Windows 锁屏界面", duration: 4.5)
                                    return
                                }
                                guard store.faceIdUnlockPhase != .authenticating && store.faceIdUnlockPhase != .unlocking else {
                                    store.showTransientToast("正在解锁中，请稍候...")
                                    return
                                }
                                onTriggerFaceIdUnlock?()
                            }
                        }
                    }
                    .remoteCard()

                    VStack(spacing: 0) {
                        RemoteSwitchRowView(title: "远控结束后，被控端锁屏", icon: "lock", isOn: $store.lockOnDisconnect) {
                            store.applyLockOnDisconnect($0, bridge: bridge)
                        }
                    }
                    .remoteCard()

                    VStack(spacing: 0) {
                        RemoteSwitchRowView(
                            title: "被控端静音运行",
                            icon: "speaker.slash",
                            subtitle: store.hostMuted ? "被控端已静音，关闭后恢复" : "静音电脑扬声器，手机仍可听声",
                            isOn: $store.hostMuted
                        ) { store.applyHostMute($0, bridge: bridge) }

                        if store.hostMuted {
                            RemoteRowDividerView()
                            RemoteSwitchRowView(title: "远程结束后，恢复被控端声音设置", isOn: $store.restoreHostSoundOnExit) {
                                store.applyRestoreMute($0, bridge: bridge)
                            }
                            .background(Color.black.opacity(0.18))
                        }
                    }
                    .remoteCard()

                    VStack(spacing: 0) {
                        RemoteNavRowView(title: "被控端防窥模式", icon: "eye.slash", valueText: store.privacyMode.label) {
                            push(.securityPrivacy)
                        }
                    }
                    .remoteCard()

                    VStack(spacing: 0) {
                        RemoteSwitchRowView(
                            title: "同步剪贴板",
                            icon: "doc.on.clipboard",
                            subtitle: "默认关闭避免系统弹窗；电脑→手机始终可用，需粘贴到电脑请用键盘粘贴按钮",
                            linkTitle: "去设置",
                            onLinkTap: {
                                if let u = URL(string: UIApplication.openSettingsURLString) {
                                    UIApplication.shared.open(u)
                                }
                            },
                            isOn: $store.clipboardSyncEnabled
                        ) { _ in store.persist() }
                    }
                    .remoteCard()
                }
                .padding(14)
                .padding(.bottom, Self.bottomSafeScrollPadding())
            }
            .modifier(DrawerScrollEdgeFadeModifier(fadeHeight: 6))
        }
    }

    private var securityPrivacyPage: some View {
        VStack(spacing: 0) {
            RemoteDrawerHeaderView(title: "被控端防窥模式", onBack: pop)
            ScrollView(showsIndicators: false) {
                VStack(spacing: 12) {
                    VStack(spacing: 0) {
                        ForEach(Array(IOSPrivacyMode.allCases.enumerated()), id: \.element.id) { idx, mode in
                            let sel = store.privacyMode == mode
                            Button {
                                withAnimation(.easeOut(duration: 0.18)) {
                                    store.applyPrivacy(mode, bridge: bridge)
                                }
                                store.showTransientToast("防窥模式已切换为：\(mode.label)")
                            } label: {
                                HStack(spacing: 12) {
                                    ZStack {
                                        Circle()
                                            .fill(sel ? RemotePalette.primaryBlue : Color.white.opacity(0.16))
                                            .frame(width: 16, height: 16)
                                        if sel { Circle().fill(Color.white).frame(width: 6, height: 6) }
                                    }
                                    Text(mode.label).font(.system(size: 14.5)).foregroundStyle(.white)
                                    Spacer()
                                }
                                .padding(.horizontal, 14)
                                .padding(.vertical, 14)
                            }
                            .buttonStyle(.plain)
                            if idx < IOSPrivacyMode.allCases.count - 1 { RemoteRowDividerView() }
                        }
                    }
                    .remoteCard()

                    if store.privacyMode == .privacyScreen {
                        VStack(alignment: .leading, spacing: 8) {
                            Text("屏保壁纸风格")
                                .font(.system(size: 12, weight: .medium))
                                .foregroundStyle(RemotePalette.textSecondary)
                                .padding(.leading, 4)

                            LazyVGrid(
                                columns: [GridItem(.flexible(), spacing: 8), GridItem(.flexible(), spacing: 8)],
                                spacing: 8
                            ) {
                                ForEach(IOSPrivacyWallpaper.allCases) { wp in
                                    let sel = store.privacyWallpaper == wp
                                    Button {
                                        store.applyPrivacyWallpaper(wp, bridge: bridge)
                                        store.showTransientToast("隐私屏保已切换为「\(wp.label)」")
                                    } label: {
                                        HStack(spacing: 8) {
                                            Circle()
                                                .fill(wp.swatchColor)
                                                .frame(width: 12, height: 12)
                                            Text(wp.label)
                                                .font(.system(size: 13, weight: sel ? .semibold : .medium))
                                                .foregroundStyle(sel ? Color(red: 0.38, green: 0.67, blue: 1.0) : .white)
                                            Spacer(minLength: 0)
                                            if sel {
                                                Image(systemName: "checkmark")
                                                    .font(.system(size: 11.5, weight: .bold))
                                                    .foregroundStyle(RemotePalette.primaryBlue)
                                            }
                                        }
                                        .padding(.horizontal, 10)
                                        .padding(.vertical, 10)
                                        .background(
                                            RoundedRectangle(cornerRadius: 10, style: .continuous)
                                                .fill(sel ? RemotePalette.primaryBlue.opacity(0.22) : Color.white.opacity(0.06))
                                        )
                                    }
                                    .buttonStyle(.plain)
                                }
                            }
                            .padding(10)
                            .remoteCard()
                        }
                        .transition(.opacity.combined(with: .move(edge: .top)))
                    }
                }
                .padding(14)
                .padding(.bottom, Self.bottomSafeScrollPadding())
            }
        }
    }

    // MARK: - Tools
    private var toolsPage: some View {
        let quickApps: [(String, String, String)] = [
            ("资源管理器", "folder", "explorer.exe"),
            ("记事本", "doc.text", "notepad.exe"),
            ("计算器", "plus.forwardslash.minus", "calc.exe"),
            ("系统设置", "gearshape", "ms-settings:"),
        ]
        return VStack(spacing: 0) {
            RemoteDrawerHeaderView(title: "工具", onBack: pop)
            ScrollView {
                VStack(spacing: 10) {
                    VStack(spacing: 0) {
                        RemoteNavRowView(title: "文件传输", icon: "folder.badge.gearshape") {
                            onCloseDrawer()
                            store.showFileTransferModal = true
                        }
                        RemoteRowDividerView()
                        RemoteNavRowView(title: "远程终端", icon: "terminal", subtitle: "连接电脑 PowerShell / CMD") {
                            onCloseDrawer()
                            store.showTerminalModal = true
                        }
                        RemoteRowDividerView()
                        RemoteNavRowView(
                            title: "端口映射",
                            icon: "network",
                            subtitle: bridge.portForwards.isEmpty ? "将电脑内网服务映射至本机" : "运行中 \(bridge.portForwards.count) 条隧道"
                        ) {
                            onCloseDrawer()
                            store.showPortForwardModal = true
                        }
                    }
                    .remoteCard()

                    RemoteSectionHeader(title: "快捷打开")
                    VStack(spacing: 0) {
                        ForEach(Array(quickApps.enumerated()), id: \.offset) { idx, app in
                            RemoteNavRowView(title: app.0, icon: app.1) {
                                bridge.sendHostCommand(action: QLINK_HOST_ACTION_LAUNCH_APP, enabled: true, arg: app.2)
                                store.showTransientToast("已在电脑启动 \(app.0)")
                            }
                            if idx < quickApps.count - 1 { RemoteRowDividerView() }
                        }
                    }
                    .remoteCard()
                }
                .padding(12)
                .padding(.bottom, Self.bottomSafeScrollPadding())
            }
            .modifier(DrawerScrollEdgeFadeModifier(fadeHeight: 6))
        }
    }

    // MARK: - More + Network Status + Auto Hide + Background Keep-Alive + System Actions
    private var morePage: some View {
        VStack(spacing: 0) {
            RemoteDrawerHeaderView(title: "更多", onBack: pop)
            ScrollView {
                VStack(spacing: 10) {
                    VStack(spacing: 0) {
                        RemoteNavRowView(title: "网络状态", icon: "globe", valueText: "\(Int(telemetryStore.telemetry.rttMs)) ms") { push(.moreNetwork) }
                        RemoteRowDividerView()
                        RemoteNavRowView(title: "自动隐藏工具栏", icon: "hand.tap", valueText: store.autoHideToolbar.label) { push(.moreAutoHide) }
                        RemoteRowDividerView()
                        RemoteSwitchRowView(
                            title: "智能鼠标",
                            icon: "computermouse",
                            subtitle: "开启触控板指针加速曲线，关闭后为 1:1 线性映射",
                            isOn: $store.smartMouseEnabled
                        ) { _ in store.persist() }
                    }
                    .remoteCard()

                    VStack(spacing: 0) {
                        RemoteNavRowView(
                            title: "后台保活宽限",
                            icon: "timer",
                            valueText: RemoteSessionStore.formatBgGraceDuration(store.bgGraceDurationSec)
                        ) { push(.moreBgKeepAlive) }
                        RemoteRowDividerView()
                        RemoteSwitchRowView(
                            title: "退后台自动小窗 PiP",
                            icon: "pip",
                            subtitle: "允许时退后台进入小窗",
                            isOn: $store.bgAutoPipEnabled
                        ) { _ in store.persist() }
                    }
                    .remoteCard()

                    VStack(spacing: 0) {
                        RemoteNavRowView(title: "操控指南", icon: "book.pages") {
                            onCloseDrawer()
                            store.guideStep = 0
                            store.showGuideOverlay = true
                        }
                        RemoteRowDividerView()
                        RemoteNavRowView(title: "一键更新被控端", icon: "arrow.down.circle") {
                            showHostUpdateConfirm = true
                        }
                    }
                    .remoteCard()
                }
                .padding(14)
                .padding(.bottom, Self.bottomSafeScrollPadding())
            }
            .modifier(DrawerScrollEdgeFadeModifier(fadeHeight: 6))
        }
    }

    private var networkStatusPage: some View {
        let t = telemetryStore.telemetry
        let fresh = bridge.isConnected && Date().timeIntervalSince(bridge.lastTelemetryAt) < 2.5
        return VStack(spacing: 0) {
            RemoteDrawerHeaderView(title: "网络状态", onBack: pop)
            ScrollView {
                VStack(spacing: 10) {
                    VStack(alignment: .leading, spacing: 7) {
                        HStack(spacing: 8) {
                            NetworkSignalBarsView(connected: bridge.isConnected, rttMs: t.rttMs)
                            Text(fresh && t.rttMs.isFinite && t.rttMs > 0 ? String(format: "网络延时：%.0f ms", t.rttMs) : "网络延时：—")
                                .font(.system(size: 15.5, weight: .bold))
                                .foregroundStyle(.white)
                        }
                        .padding(.bottom, 4)
                        kv("估算帧延时", fresh && t.displayFrameDelayMs.isFinite && t.displayFrameDelayMs > 0 ? String(format: "%.1f ms", t.displayFrameDelayMs) : "—")
                        if fresh && t.segmentedSumMs > 0.1 {
                            kv(
                                "分项耗时",
                                String(
                                    format: "cap %.1f · enc %.1f · net %.1f · dec %.1f · sub %.1f ms",
                                    t.capP50Ms, t.encP50Ms, t.netFecP50Ms, t.decP50Ms, t.presentP50Ms
                                )
                            )
                        }
                        kv("显示帧率", fresh ? (t.renderedFps.map { String(format: "%.0f fps", $0) } ?? "—") : "—")
                        kv("带宽占用", fresh ? String(format: "%.1f Mbps", t.kbps / 1000) : "—")
                        kv("丢包率", fresh ? String(format: "%.1f%%", t.lossPct) : "—")
                        RemoteRowDividerView().padding(.vertical, 3)
                        kv("连接时间", store.formattedDuration(t.connectedSecs))
                        kv("加密通道", t.routeName)
                        kv("被控端 IP", t.hostIp)
                        kv("控制端 IP", t.clientIp)
                        kv("客户端版本", "iOS v\(Bundle.main.infoDictionary?["CFBundleShortVersionString"] as? String ?? "2.0.0")")
                        kv("客户端系统", "iOS \(UIDevice.current.systemVersion)")
                        RemoteRowDividerView().padding(.vertical, 3)
                        kv("编码器", t.encoderName.isEmpty ? "—" : t.encoderName)
                        kv("编码格式", t.codecName)
                        kv("采集方式", t.captureMode)
                    }
                    .padding(14)
                    .remoteCard()

                    VStack(spacing: 0) {
                        RemoteSwitchRowView(title: "桌面显示网络状态", icon: "waveform.path.ecg", isOn: $store.showDesktopNetworkHud) { _ in store.persist() }
                    }
                    .remoteCard()
                }
                .padding(14)
                .padding(.bottom, Self.bottomSafeScrollPadding())
            }
            .modifier(DrawerScrollEdgeFadeModifier(fadeHeight: 6))
        }
    }

    private func kv(_ k: String, _ v: String) -> some View {
        HStack(alignment: .top, spacing: 8) {
            Text(k).font(.system(size: 12.5)).foregroundStyle(RemotePalette.textSecondary).frame(width: 82, alignment: .leading)
            Text(v).font(.system(size: 12.5, weight: .medium)).foregroundStyle(.white).frame(maxWidth: .infinity, alignment: .leading)
        }
    }

    private var touchModeInfoPopover: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack {
                Text("操控模式说明")
                    .font(.system(size: 13, weight: .semibold))
                    .foregroundStyle(.white)
                Spacer()
                Button {
                    showTouchModeInfo = false
                } label: {
                    Image(systemName: "xmark.circle.fill")
                        .font(.system(size: 15))
                        .foregroundStyle(.white.opacity(0.55))
                }
                .buttonStyle(.plain)
            }
            RemoteRowDividerView()
            ScrollView(.vertical, showsIndicators: false) {
                VStack(alignment: .leading, spacing: 7) {
                    touchHelpRow("平板触控模式", "原生多点触控直通 Windows（最高 5 指与滚动）。")
                    touchHelpRow("精准指针", "单指移动光标，轻点确认，按住拖动；三指轻点显隐虚拟鼠标。")
                    touchHelpRow("屏幕直触手势", "单指长按拖动或右键；三指长按右键；双指捏合缩放。")
                    touchHelpRow("鼠标指针模式", "整屏触控板移动光标，可搭配悬浮鼠标按键与滚轮。")
                }
            }
            .frame(maxHeight: 204)
        }
        .padding(12)
        .frame(width: 272)
        .background(RemotePalette.drawerBg)
        .preferredColorScheme(.dark)
        .modifier(IOSCompactPopoverModifier())
    }

    private func touchHelpRow(_ title: String, _ detail: String) -> some View {
        VStack(alignment: .leading, spacing: 2) {
            Text(title)
                .font(.system(size: 12, weight: .semibold))
                .foregroundStyle(.white)
            Text(detail)
                .font(.system(size: 11))
                .foregroundStyle(RemotePalette.textSecondary)
                .fixedSize(horizontal: false, vertical: true)
        }
    }

    private var autoHidePage: some View {
        VStack(spacing: 0) {
            RemoteDrawerHeaderView(title: "自动隐藏工具栏", onBack: pop)
            VStack(spacing: 0) {
                ForEach(Array(IOSAutoHideToolbarMode.allCases.enumerated()), id: \.offset) { idx, m in
                    let sel = store.autoHideToolbar == m
                    Button {
                        var tx = Transaction()
                        tx.disablesAnimations = true
                        withTransaction(tx) {
                            store.autoHideToolbar = m
                            if m == .never {
                                store.toolbarCollapsed = false
                            } else if m == .always {
                                store.toolbarCollapsed = true
                            }
                        }
                        store.persist()
                        pop()
                    } label: {
                        HStack {
                            Text(m.label).font(.system(size: 13.5)).foregroundStyle(.white)
                            Spacer()
                            if sel { Image(systemName: "checkmark").foregroundStyle(.white) }
                        }
                        .padding(.horizontal, 12)
                        .padding(.vertical, 11)
                        .background(sel ? RemotePalette.primaryBlue : Color.clear)
                    }
                    .buttonStyle(.plain)
                    if idx < IOSAutoHideToolbarMode.allCases.count - 1 { RemoteRowDividerView() }
                }
            }
            .remoteCard()
            .padding(12)
            Spacer()
        }
    }

    private var bgKeepAlivePage: some View {
        VStack(spacing: 0) {
            RemoteDrawerHeaderView(title: "后台保活宽限", onBack: pop)
            VStack(alignment: .leading, spacing: 10) {
                VStack(spacing: 0) {
                    ForEach(Array(RemoteSessionStore.allowedBgGraceDurations.enumerated()), id: \.offset) { idx, sec in
                        let sel = store.bgGraceDurationSec == sec
                        Button {
                            store.bgGraceDurationSec = sec
                            store.persist()
                            store.triggerHapticSelection()
                            store.showTransientToast("后台保活宽限已设为 \(RemoteSessionStore.formatBgGraceDuration(sec))")
                            pop()
                        } label: {
                            HStack {
                                Text(RemoteSessionStore.formatBgGraceDuration(sec))
                                    .font(.system(size: 13.5, weight: sel ? .semibold : .regular))
                                    .foregroundStyle(.white)
                                Spacer()
                                if sel {
                                    Image(systemName: "checkmark")
                                        .font(.system(size: 12, weight: .semibold))
                                        .foregroundStyle(.white)
                                }
                            }
                            .padding(.horizontal, 12)
                            .padding(.vertical, 11.5)
                            .background(sel ? RemotePalette.primaryBlue : Color.clear)
                        }
                        .buttonStyle(.plain)
                        if idx < RemoteSessionStore.allowedBgGraceDurations.count - 1 {
                            RemoteRowDividerView()
                        }
                    }
                }
                .remoteCard()

                Text("后台暂停画面，宽限期后断开；文件传输或小窗期间顺延。")
                    .font(.system(size: 11.5))
                    .foregroundStyle(RemotePalette.textSecondary)
                    .fixedSize(horizontal: false, vertical: true)
                    .padding(.horizontal, 4)
            }
            .padding(12)
            Spacer()
        }
    }

    private var systemActionsPage: some View {
        VStack(spacing: 0) {
            RemoteDrawerHeaderView(title: "系统快捷操作", onBack: pop)
            VStack(spacing: 12) {
                VStack(spacing: 0) {
                    RemoteNavRowView(title: "锁定桌面", icon: "lock") {
                        bridge.sendHostCommand(action: QLINK_HOST_ACTION_LOCK, enabled: true)
                        store.showTransientToast("已发送锁屏指令")
                    }
                    RemoteRowDividerView()
                    RemoteNavRowView(title: "重启电脑", icon: "arrow.clockwise") { powerConfirmAction = "重启电脑" }
                    RemoteRowDividerView()
                    RemoteNavRowView(title: "关机", icon: "power") { powerConfirmAction = "关机" }
                }
                .remoteCard()

                VStack(spacing: 0) {
                    RemoteNavRowView(title: "任务管理器", icon: "cpu") {
                        bridge.sendHostCommand(action: QLINK_HOST_ACTION_OPEN_TASK_MANAGER, enabled: true)
                        store.showTransientToast("已打开任务管理器")
                    }
                    RemoteRowDividerView()
                    RemoteNavRowView(title: "一键更新被控端", icon: "arrow.down.circle") {
                        showHostUpdateConfirm = true
                    }
                }
                .remoteCard()
                Spacer()
            }
            .padding(14)
        }
    }

    @ViewBuilder
    private func superResOptionPill(
        title: String,
        active: Bool,
        loading: Bool,
        disabled: Bool,
        action: @escaping () -> Void
    ) -> some View {
        Button(action: action) {
            HStack(spacing: 5) {
                if loading {
                    ProgressView()
                        .controlSize(.mini)
                        .tint(.white)
                }
                Text(title)
                    .font(.system(size: 11.5, weight: active ? .semibold : .medium))
                    .foregroundStyle(active ? Color.white : Color.white.opacity(0.84))
                    .lineLimit(1)
            }
            .frame(maxWidth: .infinity)
            .padding(.vertical, 7)
            .background(
                active ? RemotePalette.primaryBlue.opacity(0.92) : Color.white.opacity(0.08),
                in: RoundedRectangle(cornerRadius: 8, style: .continuous)
            )
            .overlay(
                RoundedRectangle(cornerRadius: 8, style: .continuous)
                    .strokeBorder(
                        active ? Color.white.opacity(0.28) : Color.white.opacity(0.12),
                        lineWidth: 0.7
                    )
            )
            .opacity(disabled && !loading ? 0.55 : 1.0)
        }
        .buttonStyle(.plain)
        .disabled(disabled)
    }
}

private struct DrawerQuickTileButton: View {
    let icon: String
    let label: String
    var active: Bool = false
    var width: CGFloat = 58
    let action: () -> Void

    var body: some View {
        Button {
            if UserDefaults.standard.object(forKey: "qlink.km.haptic") as? Bool ?? true {
                UIImpactFeedbackGenerator(style: .light).impactOccurred(intensity: 0.75)
            }
            action()
        } label: {
            VStack(spacing: 4.5) {
                ZStack {
                    Circle()
                        .fill(active ? Color.white.opacity(0.22) : Color.white.opacity(0.09))
                        .frame(width: 26, height: 26)
                    Image(systemName: icon)
                        .font(.system(size: 13, weight: .semibold))
                        .foregroundStyle(.white)
                }
                Text(label)
                    .font(.system(size: 10, weight: .medium))
                    .foregroundStyle(active ? .white : Color.white.opacity(0.9))
                    .lineLimit(1)
                    .minimumScaleFactor(0.85)
            }
            .frame(width: width, height: 54)
            .background(
                active ? RemotePalette.primaryBlue : RemotePalette.cardSurfaceAlt,
                in: RoundedRectangle(cornerRadius: 13, style: .continuous)
            )
            .overlay(
                RoundedRectangle(cornerRadius: 13, style: .continuous)
                    .strokeBorder(active ? Color.white.opacity(0.26) : RemotePalette.border, lineWidth: 0.7)
            )
        }
        .buttonStyle(.plain)
    }
}

private struct DrawerScrollEdgeFadeModifier: ViewModifier {
    var fadeHeight: CGFloat = 6

    func body(content: Content) -> some View {
        content.mask(
            VStack(spacing: 0) {
                LinearGradient(colors: [.clear, .black], startPoint: .top, endPoint: .bottom)
                    .frame(height: fadeHeight)
                Color.black
                LinearGradient(colors: [.black, .clear], startPoint: .top, endPoint: .bottom)
                    .frame(height: fadeHeight)
            }
        )
    }
}

private struct IOSCompactPopoverModifier: ViewModifier {
    func body(content: Content) -> some View {
        if #available(iOS 16.4, *) {
            content
                .presentationCompactAdaptation(.popover)
                .presentationBackground(RemotePalette.drawerBg)
        } else {
            content
        }
    }
}
