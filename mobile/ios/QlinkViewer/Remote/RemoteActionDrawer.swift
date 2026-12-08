import QlinkCore
import SwiftUI
import UIKit

enum IOSDrawerRoute: Equatable {
    case main
    case keymapProfiles
    case keymapOther
    case quality
    case screen
    case screenResolution
    case screenScale
    case peripherals
    case periphGamepad
    case periphKeyboard
    case security
    case securityPrivacy
    case tools
    case more
    case moreNetwork
    case moreAutoHide
    case systemActions

    /// Content-adaptive sheet height capability:
    /// Compact short routes stay cleanly at 1/3 height; rich scrollable routes allow 1/3 <-> 2/3 expansion.
    var allowsExpandedHeight: Bool {
        switch self {
        case .main, .quality, .keymapProfiles, .keymapOther, .more, .moreNetwork, .securityPrivacy:
            return true
        case .screen, .screenResolution, .screenScale, .peripherals, .periphGamepad,
             .periphKeyboard, .security, .tools, .moreAutoHide, .systemActions:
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
    @ObservedObject var store: RemoteSessionStore
    @ObservedObject var keymapStore: IOSKeymapStore

    let onRotateScreen: () -> Void
    let onToggleSound: () -> Void
    let onToggleRelayReconnect: (Bool) -> Void
    let onEnterPip: () -> Void
    let onExitPip: () -> Void
    let onExitRemote: () -> Void
    let onCloseDrawer: () -> Void
    var onRequestExpand: (() -> Void)? = nil
    var onRouteCanExpandChanged: ((Bool) -> Void)? = nil
    var embeddedInSheet: Bool = false

    @State private var stack: [IOSDrawerRoute] = [.main]
    @State private var powerConfirmAction: String? = nil
    @State private var showUnlockPwdAlert = false
    @State private var pwdDraft = ""
    @State private var showCreateProfileAlert = false
    @State private var newProfileNameDraft = ""

    private var current: IOSDrawerRoute { stack.last ?? .main }

    private func push(_ r: IOSDrawerRoute) {
        onRouteCanExpandChanged?(r.allowsExpandedHeight)
        if r.allowsExpandedHeight {
            onRequestExpand?()
        }
        withAnimation(.spring(response: 0.28, dampingFraction: 0.84)) {
            stack.append(r)
        }
    }

    private func pop() {
        withAnimation(.spring(response: 0.28, dampingFraction: 0.84)) {
            if stack.count > 1 {
                stack.removeLast()
                onRouteCanExpandChanged?(current.allowsExpandedHeight)
            } else {
                onCloseDrawer()
            }
        }
    }

    var body: some View {
        Group {
            switch current {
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
            case .periphGamepad:
                peripheralDetailPage(
                    title: "手柄",
                    empty: store.connectedGamepadCount > 0 ? "已连接 \(store.connectedGamepadCount) 个手柄" : "没有可连接手柄",
                    desc: "关于手柄连接：最多支持 4 个 Xbox / PlayStation / MFi 蓝牙手柄同时连接，由 Qlink ViGEmBus 低延迟直通电脑。"
                )
            case .periphKeyboard:
                peripheralDetailPage(
                    title: "键盘",
                    empty: store.connectedKeyboardName == "无" ? "没有可连接键盘" : "已连接：\(store.connectedKeyboardName)",
                    desc: "支持蓝牙 / 有线连接键盘，兼容全平台的键盘需切换至 iOS 模式即可直通完整物理键码。"
                )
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
            case .systemActions:
                systemActionsPage
            }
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
        .alert("设置本地自动解锁密码", isPresented: $showUnlockPwdAlert) {
            SecureField("Windows 锁屏密码 / PIN", text: $pwdDraft)
            Button("保存") {
                store.autoUnlockPassword = pwdDraft
                store.autoUnlockEnabled = !pwdDraft.isEmpty
                store.persist()
            }
            Button("取消", role: .cancel) {}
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
    }

    // MARK: - Main Top-Level Console
    private var mainPage: some View {
        ScrollView(showsIndicators: false) {
            VStack(alignment: .leading, spacing: 11) {
                // Top Traffic & Security Warning
                VStack(alignment: .leading, spacing: 5) {
                    HStack {
                        HStack(spacing: 6) {
                            Circle().fill(RemotePalette.textSecondary).frame(width: 6, height: 6)
                            Text("本次连接已使用数据流量")
                                .font(.system(size: 11.5))
                                .foregroundStyle(RemotePalette.textSecondary)
                        }
                        Spacer()
                        Text(store.formattedSessionDataMb(bridge.telemetry.bytesRxTotal))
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

                // Horizontal Refined Quick Tiles (rounded Apple Control-Center icons)
                ScrollView(.horizontal, showsIndicators: false) {
                    HStack(spacing: 8) {
                        RemoteQuickTileButton(icon: "power", label: "退出远控", action: onExitRemote)
                        if !store.viewOnly {
                            RemoteQuickTileButton(icon: "eye.slash.circle", label: "隐藏底栏") {
                                onCloseDrawer()
                                store.toolbarCollapsed = true
                            }
                        }
                        RemoteQuickTileButton(icon: "rectangle.portrait.rotate", label: "旋转屏幕", action: onRotateScreen)
                        RemoteQuickTileButton(
                            icon: store.soundEnabled ? "speaker.wave.2.fill" : "speaker.slash.fill",
                            label: "声音",
                            active: store.soundEnabled,
                            action: onToggleSound
                        )
                        RemoteQuickTileButton(icon: "eye", label: "仅观看", active: store.viewOnly) {
                            store.viewOnly.toggle()
                            store.showTransientToast(store.viewOnly ? "已开启仅观看模式" : "已恢复远程操控")
                        }
                        RemoteQuickTileButton(icon: "pip", label: "小窗模式", active: store.isPipMode) {
                            onCloseDrawer()
                            onEnterPip()
                        }
                        if !store.viewOnly {
                            RemoteQuickTileButton(icon: "arrow.up.left.and.arrow.down.right", label: "全屏窗口", active: store.fullscreenWindowGuideActive) {
                                store.fullscreenWindowGuideActive.toggle()
                                onCloseDrawer()
                                store.showTransientToast(store.fullscreenWindowGuideActive ? "请点击需要全屏的窗口" : "已退出全屏窗口引导")
                            }
                            if store.quickSwitchScreenInTopBar {
                                RemoteQuickTileButton(icon: "display.2", label: "切换屏幕") {
                                    guard bridge.displays.count > 1 else {
                                        store.showTransientToast("当前主机仅有 1 个显示器")
                                        return
                                    }
                                    let next = (bridge.activeDisplayIndex + 1) % UInt32(bridge.displays.count)
                                    store.switchDisplay(next, bridge: bridge)
                                }
                            }
                            if store.micQuickBarVisible {
                                RemoteQuickTileButton(icon: "mic.fill", label: "麦克风", active: store.micActive) {
                                    store.micActive.toggle()
                                    bridge.setMicCaptureEnabled(store.micActive && bridge.isConnected && !store.viewOnly)
                                    store.showTransientToast(store.micActive ? "远程麦克风实时传声已开启" : "远程麦克风已关闭")
                                }
                            }
                        }
                    }
                    .padding(.horizontal, 2)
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
                        RemoteSegmentedBarView(
                            options: [.init(0, "屏幕触控"), .init(1, "鼠标指针")],
                            selectedIndex: store.inputMode == .touch ? 0 : 1
                        ) { idx in
                            store.inputMode = idx == 0 ? .touch : .mousePointer
                            store.persist()
                        }
                        .padding(8)

                        RemoteRowDividerView()

                        if store.inputMode == .mousePointer {
                            RemoteSwitchRowView(title: "显示鼠标按键", isOn: $store.showMouseButtons) { _ in store.persist() }
                            RemoteRowDividerView()
                            RemoteSliderRowView(
                                title: "指针移动速度",
                                value: $store.pointerSpeed,
                                range: 0.4...2.5,
                                valueLabel: String(format: "%.1fx", store.pointerSpeed)
                            ) { store.persist() }
                        } else {
                            RemoteSwitchRowView(
                                title: "平板触控模式 (按住拖拽)",
                                subtitle: "按下直接触发左键按住并跟随手指滑动，适合触屏与游戏拖拽。",
                                isOn: $store.tabletTouchMode
                            ) { _ in store.persist() }
                            RemoteRowDividerView()
                            RemoteSwitchRowView(title: "显示光标位置", isOn: $store.virtualMouseInTouch) { _ in store.persist() }
                        }
                    }
                    .remoteCard()
                } else {
                    Text("当前处于仅观看模式，已隐藏所有操控键位与输入功能；如需操作请关闭上方「仅观看」。")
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
        }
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
                        RemoteSliderRowView(title: "按键透明度", value: $store.keymapOpacity, range: 0.25...1.0, valueLabel: "\(Int(store.keymapOpacity * 100))%") { store.persist() }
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
        let fpsList = [30, 60, 90, 144]
        return VStack(spacing: 0) {
            RemoteDrawerHeaderView(title: "画质", onBack: pop)
            ScrollView {
                VStack(alignment: .leading, spacing: 12) {
                    RemoteSectionHeader(title: "场景意图")
                    RemoteSegmentedBarView(
                        options: [.init(0, "智能"), .init(1, "办公锐利"), .init(2, "电竞极速"), .init(3, "省电")],
                        selectedIndex: max(0, min(3, store.qualityIntentMode))
                    ) { idx in
                        store.qualityIntentMode = idx
                        switch idx {
                        case 1: // 办公锐利: native pixels + QP8 @ <=60fps
                            if store.targetFps > 60 { store.targetFps = 60 }
                        case 2: // 电竞极速: boost to >=90fps + tight VBV
                            if store.targetFps < 90 { store.targetFps = 90 }
                        case 3: // 省电: cap Host & screen to 30fps
                            store.targetFps = 30
                        default: // 智能: restore 60fps if coming from PowerSave 30fps
                            if store.targetFps < 60 { store.targetFps = 60 }
                        }
                        store.pushQuality(to: bridge)
                    }

                    RemoteSectionHeader(title: "帧率与画面")
                    RemoteSegmentedBarView(
                        options: fpsList.enumerated().map { .init($0.offset, "\($0.element)帧") },
                        selectedIndex: fpsList.firstIndex(of: store.targetFps) ?? 1
                    ) { idx in
                        let chosenFps = fpsList[idx]
                        store.targetFps = chosenFps
                        if store.qualityIntentMode == 3 && chosenFps > 30 {
                            store.qualityIntentMode = 0
                        } else if store.qualityIntentMode == 1 && chosenFps > 60 {
                            store.qualityIntentMode = 0
                        }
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
                                range: 2000...50000,
                                valueLabel: "\(Int(store.customBitrateKbps))Kbps"
                            ) { store.pushQuality(to: bridge) }
                        }
                    }
                    .padding(6)
                    .remoteCard()

                    Text("使用流量时，预估消耗：\(store.estimatedMbPerMin) MB/分钟")
                        .font(.system(size: 12))
                        .foregroundStyle(RemotePalette.textSecondary)
                        .padding(.leading, 4)

                    HStack(spacing: 6) {
                        Image(systemName: "info.circle")
                            .font(.system(size: 12))
                            .foregroundStyle(RemotePalette.textSecondary)
                        Text("色彩格式：HEVC 4:2:0 硬件解码（iOS VideoToolbox 暂不支持 4:4:4）")
                            .font(.system(size: 11.5))
                            .foregroundStyle(RemotePalette.textSecondary)
                    }
                    .padding(.horizontal, 4)

                    VStack(spacing: 0) {
                        RemoteSwitchRowView(
                            title: "使用中转改善网络",
                            icon: "arrow.left.arrow.right.circle",
                            subtitle: store.allowPureRelay
                                ? "优先借助中转辅助 P2P 打洞降低延迟、提升帧率与画质；P2P 完全不可用时自动切换纯中转。仅本次远控生效，退出自动关闭。"
                                : "优先借助中转辅助 P2P 打洞提速；中转服务维护中，暂不切换纯中转。仅本次远控生效，退出自动关闭。",
                            isOn: $store.forceRelayBoost
                        ) { enabled in
                            onToggleRelayReconnect(enabled)
                        }
                    }
                    .remoteCard()
                }
                .padding(14)
            }
        }
    }

    // MARK: - Screen + Resolution + Scale
    private var screenPage: some View {
        let displays = bridge.displays.isEmpty
            ? [RemoteDisplayInfo(index: 0, device_name: "DISPLAY1", friendly_name: "主显示器 1", width: 1920, height: 1080, refresh_hz: 60, scale_pct: 100, is_primary: true, is_virtual: false)]
            : bridge.displays
        let activeDisp = displays.first(where: { $0.index == bridge.activeDisplayIndex }) ?? displays[0]

        return VStack(spacing: 0) {
            RemoteDrawerHeaderView(title: "屏幕", onBack: pop)
            ScrollView {
                VStack(spacing: 10) {
                    RemoteSectionHeader(title: "多显示屏管理")
                    VStack(spacing: 0) {
                        ForEach(displays) { disp in
                            let sel = disp.index == bridge.activeDisplayIndex
                            Button {
                                store.switchDisplay(disp.index, bridge: bridge)
                            } label: {
                                HStack(spacing: 10) {
                                    ZStack {
                                        Circle()
                                            .fill(sel ? RemotePalette.primaryBlue : Color.white.opacity(0.16))
                                            .frame(width: 15, height: 15)
                                        if sel { Circle().fill(Color.white).frame(width: 5, height: 5) }
                                    }
                                    Text(disp.friendly_name)
                                        .font(.system(size: 14.5, weight: .medium))
                                        .foregroundStyle(.white)
                                    if disp.is_virtual {
                                        Text("虚拟超级屏")
                                            .font(.system(size: 11, weight: .semibold))
                                            .foregroundStyle(RemotePalette.primaryBlue)
                                    }
                                    Spacer()
                                }
                                .padding(.horizontal, 14)
                                .padding(.vertical, 13)
                                .background(sel ? Color.white.opacity(0.08) : Color.clear)
                            }
                            .buttonStyle(.plain)
                            RemoteRowDividerView()
                        }
                        // Encoding scale FIRST (recommended): adapts stream size without touching Host physical resolution/Hz
                        RemoteNavRowView(title: "编码缩放", valueText: store.selectedScalePct == 100 ? "推荐 100% · 保高刷" : "\(store.selectedScalePct)% · 不改物理屏") { push(.screenScale) }
                        RemoteRowDividerView()
                        RemoteNavRowView(title: "物理分辨率", valueText: "\(activeDisp.width) × \(activeDisp.height)") { push(.screenResolution) }
                    }
                    .remoteCard()

                    RemoteSectionHeader(title: "虚拟超级屏 · \(bridge.vddStatus == "active" ? (bridge.vddSoloActive ? "独占熄屏中" : "运行中") : (bridge.vddStatus == "ready" ? "驱动就绪" : "需安装驱动"))")
                    VStack(spacing: 0) {
                        VStack(alignment: .leading, spacing: 6) {
                            let hostHz = store.hostPhysicalRefreshHz(bridge: bridge)
                            Text("超级屏刷新率（默认继承主机 \(hostHz)Hz）")
                                .font(.system(size: 12))
                                .foregroundStyle(.white.opacity(0.78))
                            HStack(spacing: 5) {
                                ForEach([(0, "跟随电脑"), (60, "60"), (120, "120"), (144, "144"), (165, "165"), (240, "240")], id: \.0) { hz, lbl in
                                    let sel = store.vddRefreshHz == hz
                                    Button {
                                        store.vddRefreshHz = hz
                                        store.persist()
                                    } label: {
                                        Text(lbl)
                                            .font(.system(size: 11.5, weight: sel ? .semibold : .regular))
                                            .foregroundStyle(.white)
                                            .frame(maxWidth: .infinity)
                                            .frame(height: 28)
                                            .background(sel ? RemotePalette.primaryBlue : Color.white.opacity(0.10))
                                            .clipShape(RoundedRectangle(cornerRadius: 7))
                                    }
                                    .buttonStyle(.plain)
                                }
                            }
                        }
                        .padding(.horizontal, 14)
                        .padding(.vertical, 10)
                        RemoteRowDividerView()
                        Button {
                            store.createVirtualDisplay(solo: false, bridge: bridge)
                        } label: {
                            HStack(spacing: 10) {
                                Image(systemName: "plus.rectangle.on.rectangle")
                                    .foregroundStyle(RemotePalette.primaryBlue)
                                VStack(alignment: .leading, spacing: 2) {
                                    Text("开启扩展虚拟超级屏")
                                        .font(.system(size: 14.5, weight: .medium))
                                        .foregroundStyle(.white)
                                    Text("按本机分辨率与\(store.vddRefreshHz <= 0 ? "主机高刷" : "\(store.vddRefreshHz)Hz") 1:1 创建无黑边扩展屏")
                                        .font(.system(size: 11.5))
                                        .foregroundStyle(.white.opacity(0.62))
                                }
                                Spacer()
                            }
                            .padding(.horizontal, 14)
                            .padding(.vertical, 12)
                        }
                        .buttonStyle(.plain)
                        RemoteRowDividerView()
                        Button {
                            store.createVirtualDisplay(solo: true, bridge: bridge)
                        } label: {
                            HStack(spacing: 10) {
                                Image(systemName: "eye.slash.fill")
                                    .foregroundStyle(bridge.vddSoloActive ? RemotePalette.primaryBlue : .white.opacity(0.78))
                                VStack(alignment: .leading, spacing: 2) {
                                    Text("独占虚拟屏（硬件熄屏防窥）")
                                        .font(.system(size: 14.5, weight: .medium))
                                        .foregroundStyle(.white)
                                    Text("断开远端实体显示器输出，断连/崩溃自动恢复")
                                        .font(.system(size: 11.5))
                                        .foregroundStyle(.white.opacity(0.62))
                                }
                                Spacer()
                            }
                            .padding(.horizontal, 14)
                            .padding(.vertical, 12)
                        }
                        .buttonStyle(.plain)
                        if bridge.vddStatus == "active" || displays.contains(where: { $0.is_virtual }) {
                            RemoteRowDividerView()
                            Button {
                                store.destroyVirtualDisplays(bridge: bridge)
                            } label: {
                                HStack {
                                    Spacer()
                                    Text("关闭虚拟超级屏 / 恢复实体屏")
                                        .font(.system(size: 13.5, weight: .medium))
                                        .foregroundStyle(Color.red.opacity(0.92))
                                    Spacer()
                                }
                                .padding(.vertical, 11)
                            }
                            .buttonStyle(.plain)
                        }
                    }
                    .remoteCard()

                    VStack(spacing: 0) {
                        RemoteSwitchRowView(
                            title: "快速切换屏幕",
                            icon: "rectangle.2.swap",
                            subtitle: "开启后可在【操作】顶部快捷栏快速切换下一个屏幕。",
                            isOn: $store.quickSwitchScreenInTopBar
                        ) { _ in store.persist() }
                    }
                    .remoteCard()

                    VStack(spacing: 0) {
                        RemoteSwitchRowView(
                            title: "自适应防遮挡",
                            icon: "iphone.landscape",
                            subtitle: "开启后，底部露出显示屏分辨率的画面将会避开灵动岛/刘海等遮挡区域。",
                            isOn: $store.adaptiveNotchAvoidance
                        ) { _ in store.persist() }
                    }
                    .remoteCard()
                }
                .padding(14)
            }
        }
    }

    private var screenResolutionPage: some View {
        let native = UIScreen.main.nativeBounds
        let lw = max(Int(native.width), Int(native.height))
        let lh = min(Int(native.width), Int(native.height))
        let activeDisp = bridge.displays.first(where: { $0.index == bridge.activeDisplayIndex }) ?? bridge.displays.first
        let hostNativeW = Int(activeDisp?.native_width ?? activeDisp?.width ?? 1920)
        let hostNativeH = Int(activeDisp?.native_height ?? activeDisp?.height ?? 1080)
        let curSpec = activeDisp.map { "\($0.width)x\($0.height)" } ?? store.selectedResolution
        let hostModes: [(String, String, Int, Int)] = {
            if let modes = activeDisp?.supported_modes, !modes.isEmpty {
                return modes.compactMap { m in
                    let parts = m.split(separator: "x")
                    guard parts.count == 2, let w = Int(parts[0]), let h = Int(parts[1]) else { return nil }
                    return (m, "\(w) × \(h)", w, h)
                }
            }
            return [
                ("2560x1600", "2560 × 1600", 2560, 1600),
                ("2560x1440", "2560 × 1440", 2560, 1440),
                ("1920x1200", "1920 × 1200", 1920, 1200),
                ("1920x1080", "1920 × 1080", 1920, 1080),
                ("1680x1050", "1680 × 1050", 1680, 1050),
                ("1600x900", "1600 × 900", 1600, 900),
                ("1280x720", "1280 × 720", 1280, 720),
            ]
        }()
        let items: [(String, String, Int, Int)] = [
            ("FOLLOW_HOST", "恢复被控端原生 (\(hostNativeW) × \(hostNativeH))", hostNativeW, hostNativeH),
            ("FOLLOW_DEVICE", "适配手机屏幕比例 (\(lw) × \(lh))", lw, lh),
        ] + hostModes
        return VStack(spacing: 0) {
            RemoteDrawerHeaderView(title: "分辨率", onBack: pop)
            ScrollView {
                VStack(spacing: 0) {
                    ForEach(Array(items.enumerated()), id: \.offset) { idx, it in
                        let sel = (it.0 == "FOLLOW_HOST" && curSpec == "\(hostNativeW)x\(hostNativeH)" && store.selectedResolution == "FOLLOW_HOST")
                            || (it.0 != "FOLLOW_HOST" && (curSpec == it.0 || store.selectedResolution == it.0))
                        Button {
                            store.applyResolution(spec: it.0, width: it.2, height: it.3, bridge: bridge)
                            store.showTransientToast(it.0 == "FOLLOW_HOST" ? "已恢复原生分辨率 \(it.2)×\(it.3)" : "已切换分辨率至 \(it.2)×\(it.3)")
                            pop()
                        } label: {
                            HStack {
                                Text(it.1).font(.system(size: 14)).foregroundStyle(.white)
                                Spacer()
                                if sel { Image(systemName: "checkmark").foregroundStyle(.white) }
                            }
                            .padding(.horizontal, 14)
                            .padding(.vertical, 13)
                            .background(sel ? RemotePalette.primaryBlue : Color.clear)
                        }
                        .buttonStyle(.plain)
                        if idx < items.count - 1 { RemoteRowDividerView() }
                    }
                }
                .remoteCard()
                .padding(14)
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
        VStack(spacing: 0) {
            RemoteDrawerHeaderView(title: "外设", onBack: pop)
            ScrollView {
                VStack(spacing: 10) {
                    VStack(spacing: 0) {
                        RemoteNavRowView(title: "手柄", icon: "gamecontroller", valueText: store.connectedGamepadCount > 0 ? "\(store.connectedGamepadCount)个" : "无") { push(.periphGamepad) }
                        RemoteRowDividerView()
                        RemoteNavRowView(title: "键盘", icon: "keyboard", valueText: store.connectedKeyboardName) { push(.periphKeyboard) }
                        RemoteRowDividerView()
                        RemoteNavRowView(title: "鼠标", icon: "computermouse", valueText: store.connectedMouseName) {
                            store.showTransientToast("连接蓝牙鼠标后自动直通原生指针")
                        }
                    }
                    .remoteCard()

                    VStack(spacing: 0) {
                        RemoteSwitchRowView(
                            title: "实时麦克风传声",
                            icon: "mic.fill",
                            subtitle: "将手机麦克风 48kHz 音频加密实时传输至被控电脑播放。",
                            isOn: $store.micActive
                        ) { enabled in
                            bridge.setMicCaptureEnabled(enabled && bridge.isConnected && !store.viewOnly)
                        }
                        RemoteRowDividerView()
                        RemoteSwitchRowView(
                            title: "在顶部快捷栏显示麦克风",
                            icon: "mic",
                            isOn: $store.micQuickBarVisible
                        ) { _ in store.persist() }
                    }
                    .remoteCard()
                }
                .padding(12)
            }
        }
    }

    private func peripheralDetailPage(title: String, empty: String, desc: String) -> some View {
        VStack(spacing: 0) {
            RemoteDrawerHeaderView(title: title, onBack: pop)
            VStack(spacing: 12) {
                HStack(spacing: 8) {
                    Image(systemName: "info.circle").foregroundStyle(RemotePalette.textSecondary)
                    Text(empty).font(.system(size: 13.5)).foregroundStyle(RemotePalette.textSecondary)
                }
                .frame(maxWidth: .infinity)
                .padding(.vertical, 22)
                .remoteCard()

                Text(desc)
                    .font(.system(size: 12))
                    .foregroundStyle(RemotePalette.textSecondary)
                    .frame(maxWidth: .infinity, alignment: .leading)
                Spacer()
            }
            .padding(14)
        }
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
                            subtitle: "输入 Windows 开机密码可快速解锁。Qlink 仅在本地保存密码，绝不上传至云端。",
                            linkTitle: store.autoUnlockPassword.isEmpty ? "设置密码" : "修改密码",
                            onLinkTap: { pwdDraft = store.autoUnlockPassword; showUnlockPwdAlert = true },
                            isOn: $store.autoUnlockEnabled
                        ) { enabled in
                            if enabled && store.autoUnlockPassword.isEmpty {
                                pwdDraft = ""
                                showUnlockPwdAlert = true
                            } else {
                                store.persist()
                                if enabled && !store.autoUnlockPassword.isEmpty {
                                    bridge.sendText(store.autoUnlockPassword)
                                    bridge.sendKey(vk: 0x0D, pressed: true)
                                    bridge.sendKey(vk: 0x0D, pressed: false)
                                }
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
                            subtitle: store.hostMuted ? "被控端已静音。关闭后恢复被控端声音设置。" : "被控电脑物理扬声器静音，手机仍可听声。",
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
                            subtitle: "开启后可与被控端互相复制粘贴文本。打开「从其他 App 粘贴」权限可减少弹窗问询。",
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
            }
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
            }
        }
    }

    // MARK: - Tools
    private var toolsPage: some View {
        let quickApps: [(String, String, String)] = [
            ("资源管理器", "folder", "explorer.exe"),
            ("记事本", "doc.text", "notepad.exe"),
            ("计算器", "plus.forwardslash.minus", "calc.exe"),
            ("任务管理器", "cpu", "taskmgr.exe"),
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
                        RemoteSwitchRowView(title: "小窗模式", icon: "pip", isOn: $store.isPipMode) { enabled in
                            onCloseDrawer()
                            if enabled {
                                onEnterPip()
                            } else {
                                onExitPip()
                            }
                        }
                    }
                    .remoteCard()

                    RemoteSectionHeader(title: "Qlink 原生效率套件")
                    VStack(spacing: 0) {
                        RemoteNavRowView(title: "远程终端 (ConPTY)", icon: "terminal", subtitle: "复用加密隧道直连被控端持久化 PowerShell/CMD 终端") {
                            onCloseDrawer()
                            store.showTerminalModal = true
                        }
                        RemoteRowDividerView()
                        RemoteNavRowView(
                            title: "端口映射 / 内网穿透",
                            icon: "network",
                            subtitle: bridge.portForwards.isEmpty ? "将电脑内网服务安全映射到手机本地端口" : "运行中 \(bridge.portForwards.count) 条加密隧道"
                        ) {
                            onCloseDrawer()
                            store.showPortForwardModal = true
                        }
                    }
                    .remoteCard()

                    RemoteSectionHeader(title: "被控电脑快捷打开")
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
            }
        }
    }

    // MARK: - More + Network Status + Auto Hide + System Actions
    private var morePage: some View {
        VStack(spacing: 0) {
            RemoteDrawerHeaderView(title: "更多", onBack: pop)
            ScrollView {
                VStack(spacing: 0) {
                    RemoteNavRowView(title: "网络状态", icon: "globe", valueText: "\(Int(bridge.telemetry.rttMs)) ms") { push(.moreNetwork) }
                    RemoteRowDividerView()
                    RemoteNavRowView(title: "自动隐藏工具栏", icon: "hand.tap", valueText: store.autoHideToolbar.label) { push(.moreAutoHide) }
                    RemoteRowDividerView()
                    RemoteSwitchRowView(
                        title: "智能鼠标",
                        icon: "computermouse",
                        subtitle: "自适应软件使用场景，部分老游戏出现漂移时可关闭此功能。",
                        isOn: $store.smartMouseEnabled
                    ) { _ in store.persist() }
                    RemoteRowDividerView()
                    RemoteNavRowView(title: "操控指南", icon: "book.pages") {
                        onCloseDrawer()
                        store.guideStep = 0
                        store.showGuideOverlay = true
                    }
                }
                .remoteCard()
                .padding(14)
            }
        }
    }

    private var networkStatusPage: some View {
        let t = bridge.telemetry
        return VStack(spacing: 0) {
            RemoteDrawerHeaderView(title: "网络状态", onBack: pop)
            ScrollView {
                VStack(spacing: 10) {
                    VStack(alignment: .leading, spacing: 7) {
                        HStack(spacing: 8) {
                            NetworkSignalBarsView(connected: bridge.isConnected, rttMs: t.rttMs)
                            Text("网络延时：\(Int(t.rttMs)) ms")
                                .font(.system(size: 15.5, weight: .bold))
                                .foregroundStyle(.white)
                        }
                        .padding(.bottom, 4)
                        kv("帧延时", "\(Int(t.frameDelayMs)) ms")
                        kv("帧率", "\(Int(t.fps))")
                        kv("带宽占用", String(format: "%.1f Mbps", t.kbps / 1000))
                        kv("丢包率", String(format: "%.1f%%", t.lossPct))
                        RemoteRowDividerView().padding(.vertical, 3)
                        kv("连接时间", store.formattedDuration(t.connectedSecs))
                        kv("加密通道", t.routeName)
                        kv("被控端 IP", t.hostIp)
                        kv("控制端 IP", t.clientIp)
                        kv("客户端版本", "iOS v\(Bundle.main.infoDictionary?["CFBundleShortVersionString"] as? String ?? "2.0.0")")
                        kv("客户端系统", "iOS \(UIDevice.current.systemVersion)")
                        RemoteRowDividerView().padding(.vertical, 3)
                        kv("编解码器", "硬编/硬解")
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
            }
        }
    }

    private func kv(_ k: String, _ v: String) -> some View {
        HStack(alignment: .top, spacing: 8) {
            Text(k).font(.system(size: 12.5)).foregroundStyle(RemotePalette.textSecondary).frame(width: 82, alignment: .leading)
            Text(v).font(.system(size: 12.5, weight: .medium)).foregroundStyle(.white).frame(maxWidth: .infinity, alignment: .leading)
        }
    }

    private var autoHidePage: some View {
        VStack(spacing: 0) {
            RemoteDrawerHeaderView(title: "自动隐藏工具栏", onBack: pop)
            VStack(spacing: 0) {
                ForEach(Array(IOSAutoHideToolbarMode.allCases.enumerated()), id: \.offset) { idx, m in
                    let sel = store.autoHideToolbar == m
                    Button {
                        store.autoHideToolbar = m
                        if m == .never {
                            store.toolbarCollapsed = false
                        } else if m == .always {
                            store.toolbarCollapsed = true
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
                }
                .remoteCard()
                Spacer()
            }
            .padding(14)
        }
    }
}
