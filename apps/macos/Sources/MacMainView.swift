#if os(macOS)
import AppKit
import QlinkCore
import SwiftUI

enum MacMainRoute: Equatable {
    case device(String)
    case all
    case files(String?)
    case assist
    case favorites
    case accountSecurity
    case settings
}

enum MacAuditModalKind: String, Equatable {
    case none
    case moreTools
    case portForward
}

struct RemoteSessionLaunch: Identifiable, Hashable, Codable {
    let targetDeviceId: String
    let displayName: String
    let forceRelay: Bool
    let viewOnly: Bool
    var privacyScreen: Bool = false
    var muteHost: Bool = false
    var gamepad: Bool = false
    var mic: Bool = false
    var id: String { "\(targetDeviceId)-\(viewOnly ? "view" : "ctrl")" }
}

/// 1:1 macOS adaptation of Windows `apps/desktop/src/App.tsx` (920×680 Integrated Apple Split Shell).
struct MacMainView: View {
    @ObservedObject var bridge: QlinkBridge
    @ObservedObject var hostManager: MacHostManager
    @ObservedObject var account: MacAccountStore
    @ObservedObject private var updater = MacAppUpdater.shared
    let palette: QPalette
    var initialRouteOverride: MacMainRoute? = nil
    var initialAuditModal: MacAuditModalKind = .none
    var onStartRemoteSession: (RemoteSessionLaunch) -> Void
    var onOpenTerminalWindow: (RemoteTerminalLaunch) -> Void
    var onOpenDevMonitor: () -> Void

    @State private var route: MacMainRoute = .assist
    @State private var hasPickedInitialRoute: Bool = false
    @State private var myDevOpen: Bool = true
    @State private var assistOpen: Bool = true
    @State private var pcGroupOpen: Bool = true
    @State private var mobileGroupOpen: Bool = true
    @State private var controlledExpanded: Bool = false

    // Popovers
    @State private var showUserPopover: Bool = false
    @State private var showNoticesPopover: Bool = false

    // Search & Assist state
    @State private var deviceQuery: String = ""
    @State private var showAssistCode: Bool = true
    @State private var copiedAssist: Bool = false
    @State private var partnerId: String = ""
    @State private var partnerCode: String = ""
    @State private var assistShowRecent: Bool = false
    @State private var fileTransferDeviceId: String = ""
    @State private var detectedInvite: (deviceId: String, code: String?)? = nil
    @State private var dismissedInviteId: String = ""
    @State private var confirmDeleteMobileId: String? = nil

    // Modals
    @State private var inspectDevice: AccountDevice? = nil
    @State private var editDevice: AccountDevice? = nil
    @State private var moreToolsDevice: AccountDevice? = nil
    @State private var portForwardDevice: AccountDevice? = nil
    @State private var showAddFavModal: Bool = false
    @State private var quickLaunchDevice: AccountDevice? = nil
    @State private var showProfileModal: Bool = false
    @State private var confirmTakeoverDevice: AccountDevice? = nil
    @State private var nudgingDeviceId: String? = nil
    @State private var connectingDeviceId: String? = nil
    @State private var nowTick: Date = Date()
    @AppStorage("qlink.mac.permissionGuideDismissed") private var permissionGuideDismissed: Bool = false

    private let clockTimer = Timer.publish(every: 1, on: .main, in: .common).autoconnect()

    private var selfDevice: AccountDevice? {
        account.devices.first { $0.device_id == hostManager.localDeviceId }
    }

    private var pcDevices: [AccountDevice] {
        let q = deviceQuery.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        return account.devices.filter { d in
            d.isDesktop && (q.isEmpty || d.displayLabel.lowercased().contains(q) || d.device_id.lowercased().contains(q) || (d.short_id ?? "").contains(q))
        }
    }

    private var mobileDevices: [AccountDevice] {
        let q = deviceQuery.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        return account.devices.filter { d in
            !d.isDesktop && (q.isEmpty || d.displayLabel.lowercased().contains(q) || d.device_id.lowercased().contains(q) || (d.short_id ?? "").contains(q))
        }
    }

    private var remoteControllable: [AccountDevice] {
        account.devices.filter { $0.isDesktop }
    }

    private var onlineRemoteCount: Int {
        account.devices.filter { $0.online && $0.device_id != hostManager.localDeviceId }.count
    }

    private var favoriteAccountDevices: [AccountDevice] {
        account.devices.filter { $0.is_favorite == true && $0.isDesktop }
    }

    private var totalFavorites: Int {
        favoriteAccountDevices.count + account.partnerFavorites.count
    }

    private var isLocalControlled: Bool {
        hostManager.activeViewerName != nil
    }

    var body: some View {
        ZStack {
            palette.bgWindow.ignoresSafeArea()

            if isLocalControlled && controlledExpanded {
                controlledExpandedView
            } else {
                HStack(spacing: 0) {
                    leftSidebar
                        .frame(width: 218)

                    Rectangle()
                        .fill(palette.borderHairline)
                        .frame(width: 1)

                    rightWorkspaceColumn
                }
            }

            // Top-center floating banners (Incoming request + Remote Nudge)
            VStack(spacing: 8) {
                if let req = hostManager.pendingRequest {
                    incomingRequestBar(req)
                }
                if let nudge = account.activeNudges.first {
                    MacRemoteNudgeBanner(
                        nudge: nudge,
                        onDismiss: { account.dismissNudge(id: nudge.id) },
                        onReleaseControl: {
                            let tid = account.activeControlTargetId
                            bridge.disconnect()
                            if let tid {
                                Task { await account.releaseControlSession(targetDeviceId: tid) }
                            }
                            account.dismissNudge(id: nudge.id)
                        }
                    )
                }
                Spacer()
            }
            .padding(.top, 44)
            .padding(.horizontal, 24)

            // Bottom floating Toast
            if let toast = account.toastMessage {
                VStack {
                    Spacer()
                    Text(toast)
                        .font(.system(size: 12.5, weight: .medium))
                        .foregroundStyle(.white)
                        .padding(.horizontal, 16)
                        .padding(.vertical, 8)
                        .background(Color.black.opacity(0.84), in: Capsule())
                        .shadow(color: .black.opacity(0.2), radius: 12, y: 4)
                        .padding(.bottom, 22)
                }
                .allowsHitTesting(false)
                .transition(.move(edge: .bottom).combined(with: .opacity))
            }
        }
        .ignoresSafeArea(.container, edges: .top)
        .onReceive(clockTimer) { tick in
            // Only mutate state when the elapsed clock is actually on screen (avoids 1Hz full-window SwiftUI re-renders!).
            if isLocalControlled && controlledExpanded {
                nowTick = tick
            }
            if route == .assist && account.autoClipboardDetect {
                checkClipboardForInvite()
            }
        }
        .onReceive(NotificationCenter.default.publisher(for: .qlinkOpenSettings)) { _ in
            controlledExpanded = false
            route = .settings
        }
        .onChange(of: account.devices) { devs in
            if !hasPickedInitialRoute && initialRouteOverride == nil && !devs.isEmpty {
                hasPickedInitialRoute = true
                if let firstRemote = devs.first(where: { $0.isDesktop && $0.device_id != hostManager.localDeviceId })
                    ?? devs.first(where: { $0.isDesktop }) {
                    route = .device(firstRemote.device_id)
                }
            }
        }
        .onAppear {
            hostManager.refreshPermissions()
            if let overrideRoute = initialRouteOverride {
                hasPickedInitialRoute = true
                route = overrideRoute
            } else if !hasPickedInitialRoute, let first = remoteControllable.first(where: { $0.device_id != hostManager.localDeviceId }) ?? remoteControllable.first {
                hasPickedInitialRoute = true
                route = .device(first.device_id)
            }
            if initialAuditModal == .moreTools, let first = remoteControllable.first(where: { $0.device_id != hostManager.localDeviceId }) ?? remoteControllable.first {
                moreToolsDevice = first
            } else if initialAuditModal == .portForward, let first = remoteControllable.first(where: { $0.device_id != hostManager.localDeviceId }) ?? remoteControllable.first {
                portForwardDevice = first
            }
        }
        .sheet(item: $inspectDevice) { dev in
            MacDeviceInfoModal(
                device: dev,
                isSelf: dev.device_id == hostManager.localDeviceId,
                palette: palette,
                onClose: { inspectDevice = nil },
                onOpenDetail: !qIsMobileOs(dev.os_name) ? { route = .device(dev.device_id) } : nil,
                onFileTransfer: (dev.device_id != hostManager.localDeviceId && dev.online) ? {
                    fileTransferDeviceId = dev.device_id
                    route = .files(dev.device_id)
                } : nil,
                onEdit: { editDevice = dev },
                onRemove: dev.device_id != hostManager.localDeviceId ? {
                    await account.unbindDevice(device: dev)
                    if route == .device(dev.device_id) { route = .all }
                } : nil,
                onToast: { account.showToast($0) }
            )
        }
        .sheet(item: $editDevice) { dev in
            MacDeviceEditModal(
                device: dev,
                isSelf: dev.device_id == hostManager.localDeviceId,
                palette: palette,
                onSave: { alias, mac in
                    await account.updateDeviceInfo(device: dev, alias: alias, macAddress: mac)
                },
                onRemove: dev.device_id != hostManager.localDeviceId ? {
                    await account.unbindDevice(device: dev)
                    if route == .device(dev.device_id) { route = .all }
                } : nil,
                onClose: { editDevice = nil },
                onToast: { account.showToast($0) }
            )
        }
        .sheet(item: $moreToolsDevice) { dev in
            MacDeviceMoreToolsModal(
                device: dev,
                isSelf: dev.device_id == hostManager.localDeviceId,
                palette: palette,
                onClose: { moreToolsDevice = nil },
                onEnterPrivacy: {
                    launchRemote(targetId: dev.device_id, name: dev.displayLabel, viewOnly: false, privacyScreen: true, muteHost: true)
                },
                onEnterGamepad: {
                    launchRemote(targetId: dev.device_id, name: dev.displayLabel, viewOnly: false, gamepad: true, mic: true)
                },
                onLockHost: {
                    sendQuickHostLock(device: dev)
                },
                onSendWol: {
                    triggerWol(for: dev)
                },
                onOpenEdit: {
                    editDevice = dev
                },
                onRemotePower: { action in
                    sendRemotePower(device: dev, action: action)
                }
            )
        }
        .sheet(item: $portForwardDevice) { dev in
            MacPortForwardModal(
                bridge: bridge,
                account: account,
                device: dev,
                palette: palette,
                onClose: { portForwardDevice = nil }
            )
        }
        .sheet(item: $quickLaunchDevice) { dev in
            let existing = Set((account.quickLaunches[dev.device_id] ?? []).filter { $0.kind == "app" && !$0.param.isEmpty }.map(\.param))
            MacQuickLaunchModal(
                installedApps: dev.installed_apps ?? [],
                existingTargets: existing,
                palette: palette,
                onAddMany: { newItems in
                    var items = account.quickLaunches[dev.device_id] ?? []
                    items.append(contentsOf: newItems)
                    account.saveQuickLaunch(for: dev.device_id, items: items)
                    account.showToast("已添加 \(newItems.count) 个快捷启动项")
                },
                onClose: { quickLaunchDevice = nil }
            )
        }
        .sheet(isPresented: $showAddFavModal) {
            MacAddFavoriteModal(account: account, palette: palette) {
                showAddFavModal = false
            }
        }
        .sheet(isPresented: $showProfileModal) {
            MacProfileEditModal(account: account, palette: palette) {
                showProfileModal = false
            }
        }
        .sheet(item: $account.busyConflict) { conflict in
            MacBusyConflictModal(
                conflict: conflict,
                palette: palette,
                onNudge: {
                    account.busyConflict = nil
                    Task {
                        await account.nudgeDevice(targetDeviceId: conflict.targetDeviceId, controlledByName: conflict.controlledByName)
                    }
                },
                onForceTakeover: {
                    account.busyConflict = nil
                    bridge.setForceTakeover(true)
                    launchRemote(targetId: conflict.targetDeviceId, name: conflict.targetDisplayName, viewOnly: conflict.viewOnly, forceTakeover: true)
                },
                onCancel: {
                    account.busyConflict = nil
                }
            )
        }
        .alert("确认强制接管设备？", isPresented: Binding(
            get: { confirmTakeoverDevice != nil },
            set: { if !$0 { confirmTakeoverDevice = nil } }
        )) {
            Button("取消", role: .cancel) { confirmTakeoverDevice = nil }
            Button("强制接管", role: .destructive) {
                if let dev = confirmTakeoverDevice {
                    confirmTakeoverDevice = nil
                    bridge.setForceTakeover(true)
                    launchRemote(targetId: dev.device_id, name: dev.displayLabel, viewOnly: false, forceTakeover: true)
                }
            }
        } message: {
            if let dev = confirmTakeoverDevice {
                Text("「\(dev.controllerDisplayName)」正在控制「\(dev.displayLabel)」，确定强制接管并断开对方连接吗？")
            }
        }
    }

    // MARK: - Left 218pt Full-Height Translucent Sidebar

    private var leftSidebar: some View {
        ZStack(alignment: .bottomLeading) {
            palette.bgSidebar

            VStack(spacing: 0) {
                // Brand Bar (leaves clean room for native macOS traffic lights at top-left)
                HStack(spacing: 8) {
                    QlinkBrandMark(size: 30, isDark: palette.isDark)
                    Text("Qlink")
                        .font(.system(size: 17.5, weight: .bold, design: .rounded))
                        .foregroundStyle(palette.textPrimary)
                    QChannelBadge(palette: palette) {
                        onOpenDevMonitor()
                    }
                    Spacer()
                }
                .padding(.top, 36)
                .padding(.horizontal, 14)
                .padding(.bottom, 12)

                // Controlled Sidebar Card
                if isLocalControlled {
                    Button {
                        controlledExpanded = true
                    } label: {
                        VStack(alignment: .leading, spacing: 4) {
                            HStack {
                                Text("本机被控中")
                                    .font(.system(size: 13.5, weight: .bold))
                                    .foregroundStyle(.white)
                                Spacer()
                                Image(systemName: "arrow.up.right")
                                    .font(.system(size: 11, weight: .bold))
                                    .foregroundStyle(.white.opacity(0.9))
                            }
                            Text("当前有 1 台设备正在控制此电脑")
                                .font(.system(size: 11.5))
                                .foregroundStyle(.white.opacity(0.88))
                                .lineLimit(2)
                        }
                        .padding(.horizontal, 12)
                        .padding(.vertical, 11)
                        .background(
                            LinearGradient(
                                colors: [Color(hex: 0x277EFF), Color(hex: 0x3A8EFF), Color(hex: 0x4D9CFF)],
                                startPoint: .topLeading,
                                endPoint: .bottomTrailing
                            ),
                            in: RoundedRectangle(cornerRadius: 11, style: .continuous)
                        )
                        .shadow(color: Color(hex: 0x2575FF, alpha: 0.28), radius: 10, y: 4)
                    }
                    .buttonStyle(.plain)
                    .padding(.horizontal, 11)
                    .padding(.bottom, 10)
                }

                // Scrollable Navigation Groups
                ScrollView(showsIndicators: false) {
                    VStack(alignment: .leading, spacing: 14) {
                        // Group 1: 我的设备
                        VStack(alignment: .leading, spacing: 4) {
                            sidebarGroupHeader(title: "我的设备", icon: "display", isOpen: myDevOpen) {
                                withAnimation(.easeOut(duration: 0.2)) { myDevOpen.toggle() }
                            }
                            if myDevOpen {
                                ForEach(remoteControllable) { dev in
                                    let isActive = (route == .device(dev.device_id))
                                    let busyOther = dev.isControlledByOther(localDeviceId: hostManager.localDeviceId)
                                    sidebarRow(isActive: isActive) {
                                        QOsTileIcon(osName: dev.os_name, online: dev.online, size: 22)
                                        Text(dev.displayLabel)
                                            .font(.system(size: 13, weight: isActive ? .semibold : .regular))
                                            .foregroundStyle(isActive ? palette.accent : palette.textPrimary)
                                            .lineLimit(1)
                                        Spacer()
                                        if busyOther {
                                            Text("被控中")
                                                .font(.system(size: 10, weight: .semibold))
                                                .foregroundStyle(palette.orange)
                                                .padding(.horizontal, 5)
                                                .padding(.vertical, 1.5)
                                                .background(palette.orangeSoft, in: Capsule())
                                        } else if dev.online {
                                            QPulseDot(online: true, size: 6)
                                        }
                                    } action: {
                                        route = .device(dev.device_id)
                                    }
                                }

                                sidebarRow(isActive: route == .all) {
                                    QNavIconPill(symbol: "square.grid.2x2", tone: .accent)
                                    Text("全部设备")
                                        .font(.system(size: 13, weight: route == .all ? .semibold : .regular))
                                        .foregroundStyle(route == .all ? palette.accent : palette.textPrimary)
                                    Spacer()
                                } action: {
                                    route = .all
                                }
                            }
                        }

                        // Group 2: 文件与传输
                        VStack(alignment: .leading, spacing: 4) {
                            Text("文件与传输")
                                .font(.system(size: 11, weight: .semibold))
                                .foregroundStyle(palette.textTertiary)
                                .padding(.horizontal, 10)
                                .padding(.bottom, 2)

                            let filesActive: Bool = {
                                if case .files = route { return true }
                                return false
                            }()
                            sidebarRow(isActive: filesActive) {
                                QNavIconPill(symbol: "folder.fill", tone: .indigo)
                                Text("文件传输")
                                    .font(.system(size: 13, weight: filesActive ? .semibold : .regular))
                                    .foregroundStyle(filesActive ? palette.accent : palette.textPrimary)
                                Spacer()
                                if onlineRemoteCount > 0 {
                                    Text("\(onlineRemoteCount)")
                                        .font(.system(size: 11, weight: .semibold))
                                        .foregroundStyle(palette.textSecondary)
                                        .padding(.horizontal, 6)
                                        .padding(.vertical, 1)
                                        .background(palette.bgSubtle, in: Capsule())
                                }
                            } action: {
                                route = .files(fileTransferDeviceId.isEmpty ? nil : fileTransferDeviceId)
                            }
                        }

                        // Group 3: 远程协助
                        VStack(alignment: .leading, spacing: 4) {
                            sidebarGroupHeader(title: "远程协助", icon: "globe", isOpen: assistOpen) {
                                withAnimation(.easeOut(duration: 0.2)) { assistOpen.toggle() }
                            }
                            if assistOpen {
                                sidebarRow(isActive: route == .assist) {
                                    QNavIconPill(symbol: "link", tone: .teal)
                                    Text("开始协助")
                                        .font(.system(size: 13, weight: route == .assist ? .semibold : .regular))
                                        .foregroundStyle(route == .assist ? palette.accent : palette.textPrimary)
                                    Spacer()
                                    if hostManager.isHosting {
                                        QPulseDot(online: true, size: 6)
                                    }
                                } action: {
                                    route = .assist
                                }

                                sidebarRow(isActive: route == .favorites) {
                                    QNavIconPill(symbol: "bookmark.fill", tone: .amber)
                                    Text("收藏设备")
                                        .font(.system(size: 13, weight: route == .favorites ? .semibold : .regular))
                                        .foregroundStyle(route == .favorites ? palette.accent : palette.textPrimary)
                                    Spacer()
                                    if totalFavorites > 0 {
                                        Text("\(totalFavorites)")
                                            .font(.system(size: 11, weight: .semibold))
                                            .foregroundStyle(palette.textSecondary)
                                            .padding(.horizontal, 6)
                                            .padding(.vertical, 1)
                                            .background(palette.bgSubtle, in: Capsule())
                                    }
                                } action: {
                                    route = .favorites
                                }
                            }
                        }
                    }
                    .padding(.horizontal, 10)
                    .padding(.bottom, 12)
                }

                // Bottom-Left Account Card + Popover (Profile Edit / Account Security / Logout)
                VStack(spacing: 0) {
                    Rectangle().fill(palette.borderHairline).frame(height: 1)
                    if let user = account.user {
                        Button {
                            showUserPopover.toggle()
                        } label: {
                            HStack(spacing: 9) {
                                QUserAvatarView(
                                    avatar: user.avatar,
                                    displayName: user.display_name.isEmpty ? user.username : user.display_name,
                                    size: 30
                                )

                                VStack(alignment: .leading, spacing: 1) {
                                    Text(user.display_name.isEmpty ? user.username : user.display_name)
                                        .font(.system(size: 12.5, weight: .semibold))
                                        .foregroundStyle(palette.textPrimary)
                                        .lineLimit(1)
                                    Text(user.email ?? user.username)
                                        .font(.system(size: 11))
                                        .foregroundStyle(palette.textTertiary)
                                        .lineLimit(1)
                                }
                                Spacer()
                            }
                            .padding(.horizontal, 10)
                            .padding(.vertical, 8)
                            .background(
                                RoundedRectangle(cornerRadius: 10, style: .continuous)
                                    .fill(route == .accountSecurity ? palette.bgActive : Color.clear)
                            )
                        }
                        .buttonStyle(.plain)
                        .padding(10)
                        .popover(isPresented: $showUserPopover, arrowEdge: .top) {
                            VStack(alignment: .leading, spacing: 4) {
                                Button {
                                    showUserPopover = false
                                    showProfileModal = true
                                } label: {
                                    Label("编辑个人信息", systemImage: "pencil")
                                        .frame(maxWidth: .infinity, alignment: .leading)
                                        .padding(.horizontal, 10)
                                        .padding(.vertical, 6)
                                }
                                .buttonStyle(.plain)

                                Button {
                                    showUserPopover = false
                                    route = .accountSecurity
                                } label: {
                                    Label("账号与安全", systemImage: "checkmark.shield")
                                        .frame(maxWidth: .infinity, alignment: .leading)
                                        .padding(.horizontal, 10)
                                        .padding(.vertical, 6)
                                }
                                .buttonStyle(.plain)

                                Divider()

                                Button(role: .destructive) {
                                    showUserPopover = false
                                    hostManager.stopHosting()
                                    account.logout()
                                } label: {
                                    Label("退出登录", systemImage: "rectangle.portrait.and.arrow.right")
                                        .foregroundStyle(palette.red)
                                        .frame(maxWidth: .infinity, alignment: .leading)
                                        .padding(.horizontal, 10)
                                        .padding(.vertical, 6)
                                }
                                .buttonStyle(.plain)
                            }
                            .padding(8)
                            .frame(width: 192)
                        }
                    }
                }
            }
        }
    }

    private func sidebarGroupHeader(title: String, icon: String, isOpen: Bool, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            HStack(spacing: 6) {
                Image(systemName: icon)
                    .font(.system(size: 11.5, weight: .medium))
                Text(title)
                    .font(.system(size: 12, weight: .semibold))
                Spacer()
                Image(systemName: "chevron.down")
                    .font(.system(size: 10, weight: .semibold))
                    .rotationEffect(.degrees(isOpen ? 0 : -90))
            }
            .foregroundStyle(palette.textSecondary)
            .padding(.horizontal, 10)
            .padding(.vertical, 5)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
    }

    private func sidebarRow<Content: View>(
        isActive: Bool,
        @ViewBuilder content: () -> Content,
        action: @escaping () -> Void
    ) -> some View {
        Button(action: action) {
            HStack(spacing: 8) {
                content()
            }
            .padding(.horizontal, 9)
            .frame(height: 34)
            .background(
                RoundedRectangle(cornerRadius: 9, style: .continuous)
                    .fill(isActive ? palette.bgActive : Color.clear)
            )
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
    }

    // MARK: - Right Workspace Column

    private var rightWorkspaceColumn: some View {
        VStack(spacing: 0) {
            HStack(spacing: 10) {
                Spacer()
                if let upd = updater.availableUpdate {
                    Button {
                        updater.openUpdateSheet()
                    } label: {
                        HStack(spacing: 5) {
                            Image(systemName: "arrow.down.circle.fill")
                                .font(.system(size: 12, weight: .semibold))
                            Text("新版本 v\(upd.version) · 更新")
                                .font(.system(size: 11.5, weight: .semibold))
                        }
                        .foregroundStyle(.white)
                        .padding(.horizontal, 11)
                        .padding(.vertical, 6)
                        .background(palette.accent, in: Capsule())
                    }
                    .buttonStyle(.plain)
                    .help("点击打开更新弹窗，下载并安装 Qlink v\(upd.version)")
                }
                topUtilityPill
            }
            .padding(.horizontal, 20)
            .padding(.top, 12)
            .padding(.bottom, 8)

            if shouldShowPermissionGuideCard {
                permissionGuideCard
                    .padding(.horizontal, 24)
                    .padding(.bottom, 10)
            }

            if let fileWarn = hostManager.fileAccessWarning,
               !fileWarn.isEmpty,
               route != .settings,
               !isFilesRoute {
                fileAccessWarningBar(fileWarn)
                    .padding(.horizontal, 24)
                    .padding(.bottom, 10)
            }

            Group {
                switch route {
                case .device(let devId):
                    if let dev = account.devices.first(where: { $0.device_id == devId }) {
                        deviceDetailStage(dev)
                    } else {
                        allDevicesStage
                    }
                case .all:
                    allDevicesStage
                case .files(let preselected):
                    filesStage(initialDeviceId: preselected)
                case .assist:
                    assistStage
                case .favorites:
                    favoritesStage
                case .accountSecurity:
                    MacAccountSecurityView(account: account, hostManager: hostManager, palette: palette)
                        .padding(.horizontal, 24)
                case .settings:
                    MacSettingsView(account: account, hostManager: hostManager, bridge: bridge, palette: palette)
                        .padding(.horizontal, 24)
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
        }
        .background(palette.bgCanvas)
    }

    private var isFilesRoute: Bool {
        if case .files = route { return true }
        return false
    }

    private var shouldShowPermissionGuideCard: Bool {
        guard initialRouteOverride == nil,
              route != .settings,
              !permissionGuideDismissed else {
            return false
        }
        return !hostManager.screenRecordingGranted
            || !hostManager.accessibilityGranted
            || !hostManager.inputMonitoringGranted
    }

    private var permissionGuideCard: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack(spacing: 8) {
                Image(systemName: "hand.raised.fill")
                    .font(.system(size: 13))
                    .foregroundStyle(palette.accent)
                Text("macOS 权限授权引导")
                    .font(.system(size: 13, weight: .semibold))
                    .foregroundStyle(palette.textPrimary)
                Text("按需点击授权，不会自动弹窗打扰")
                    .font(.system(size: 11))
                    .foregroundStyle(palette.textTertiary)
                Spacer()
                Button("全部权限") {
                    route = .settings
                }
                .buttonStyle(.plain)
                .font(.system(size: 11.5, weight: .medium))
                .foregroundStyle(palette.accent)
                Button {
                    permissionGuideDismissed = true
                } label: {
                    Image(systemName: "xmark")
                        .font(.system(size: 10.5, weight: .semibold))
                        .foregroundStyle(palette.textTertiary)
                        .padding(4)
                }
                .buttonStyle(.plain)
                .help("稍后再说（可随时在「设置」中查看）")
            }

            ScrollView(.horizontal, showsIndicators: false) {
                HStack(spacing: 8) {
                    if !hostManager.screenRecordingGranted {
                        permissionGuidePill(title: "屏幕录制", detail: "被控画面采集") {
                            hostManager.requestScreenRecordingPermission()
                        }
                    }
                    if !hostManager.accessibilityGranted {
                        permissionGuidePill(title: "辅助功能", detail: "远程键鼠操控") {
                            hostManager.requestAccessibilityPermission()
                        }
                    }
                    if !hostManager.inputMonitoringGranted {
                        permissionGuidePill(title: "输入监控", detail: "防窥屏 ⌘⌥P 退出") {
                            hostManager.requestInputMonitoringPermission()
                        }
                    }
                    permissionGuidePill(title: "本地网络", detail: "局域网直连", buttonTitle: "查看设置") {
                        hostManager.openSystemPrivacyPane(.localNetwork)
                    }
                }
            }

            if hostManager.isAdHocSigned {
                Text("提示：当前为 Ad-hoc 签名版本，更新后若系统权限失效，请在系统设置中重新勾选 Qlink 并重启生效。")
                    .font(.system(size: 11))
                    .foregroundStyle(palette.textTertiary)
            } else {
                Text("提示：授权完成后返回 Qlink 将自动刷新状态；若升级后权限未生效，可在系统设置中重新勾选 Qlink。")
                    .font(.system(size: 11))
                    .foregroundStyle(palette.textTertiary)
            }
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 11)
        .background(palette.bgCard, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 14, style: .continuous).strokeBorder(palette.borderCard, lineWidth: 1))
    }

    private func permissionGuidePill(
        title: String,
        detail: String,
        buttonTitle: String = "前往授权",
        action: @escaping () -> Void
    ) -> some View {
        HStack(spacing: 6) {
            VStack(alignment: .leading, spacing: 1) {
                Text(title)
                    .font(.system(size: 11.5, weight: .semibold))
                    .foregroundStyle(palette.textPrimary)
                Text(detail)
                    .font(.system(size: 10))
                    .foregroundStyle(palette.textTertiary)
            }
            Button(buttonTitle, action: action)
                .buttonStyle(.bordered)
                .controlSize(.mini)
        }
        .padding(.horizontal, 9)
        .padding(.vertical, 6)
        .background(palette.bgSubtle, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
    }

    private func fileAccessWarningBar(_ message: String) -> some View {
        HStack(spacing: 8) {
            Image(systemName: "folder.badge.questionmark")
                .font(.system(size: 12.5))
                .foregroundStyle(palette.orange)
            Text(message)
                .font(.system(size: 11.5))
                .foregroundStyle(palette.textSecondary)
                .lineLimit(2)
            Spacer(minLength: 6)
            Button("前往文件与文件夹设置") {
                hostManager.openSystemPrivacyPane(.filesAndFolders)
            }
            .buttonStyle(.bordered)
            .controlSize(.mini)
            Button {
                hostManager.clearFileAccessWarning()
            } label: {
                Image(systemName: "xmark")
                    .font(.system(size: 10.5, weight: .semibold))
                    .foregroundStyle(palette.textTertiary)
            }
            .buttonStyle(.plain)
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 8)
        .background(palette.orangeSoft.opacity(0.65), in: RoundedRectangle(cornerRadius: 11, style: .continuous))
    }

    private var topUtilityPill: some View {
        HStack(spacing: 2) {
            utilityIconBtn(symbol: "arrow.clockwise", tooltip: "刷新设备状态", active: false) {
                Task { await account.refreshDevices(silent: false) }
            }

            utilityIconBtn(
                symbol: palette.isDark ? "sun.max" : "moon",
                tooltip: palette.isDark ? "切换为浅色模式" : "切换为深色模式",
                active: false
            ) {
                account.themeMode = palette.isDark ? .light : .dark
            }

            #if QLINK_DEV_CHANNEL
            utilityIconBtn(symbol: "waveform.path.ecg", tooltip: "打开开发者实时监测台 (⌘⇧D)", active: false) {
                onOpenDevMonitor()
            }
            #endif

            Button {
                showNoticesPopover.toggle()
                account.unreadNotices = 0
            } label: {
                ZStack(alignment: .topTrailing) {
                    Image(systemName: "bell")
                        .font(.system(size: 13, weight: .medium))
                        .foregroundStyle(palette.textSecondary)
                        .frame(width: 28, height: 28)
                    if account.unreadNotices > 0 {
                        Circle()
                            .fill(palette.red)
                            .frame(width: 6, height: 6)
                            .offset(x: -5, y: 5)
                    }
                }
            }
            .buttonStyle(.plain)
            .help("系统通知与活动日志")
            .popover(isPresented: $showNoticesPopover, arrowEdge: .bottom) {
                VStack(alignment: .leading, spacing: 10) {
                    HStack {
                        Text("通知与状态")
                            .font(.system(size: 13, weight: .semibold))
                        Spacer()
                        Button("清空") { account.notices.removeAll() }
                            .buttonStyle(.plain)
                            .font(.system(size: 12))
                            .foregroundStyle(palette.accent)
                    }
                    Divider()
                    if account.notices.isEmpty {
                        Text("暂无通知记录")
                            .font(.system(size: 12))
                            .foregroundStyle(palette.textTertiary)
                            .frame(maxWidth: .infinity)
                            .padding(.vertical, 16)
                    } else {
                        ScrollView {
                            VStack(alignment: .leading, spacing: 8) {
                                ForEach(account.notices) { n in
                                    VStack(alignment: .leading, spacing: 2) {
                                        HStack {
                                            Text(n.title).font(.system(size: 12.5, weight: .semibold))
                                            Spacer()
                                            Text(n.time).font(.system(size: 11)).foregroundStyle(palette.textTertiary)
                                        }
                                        Text(n.detail).font(.system(size: 11.5)).foregroundStyle(palette.textSecondary)
                                    }
                                }
                            }
                        }
                        .frame(maxHeight: 200)
                    }
                }
                .padding(14)
                .frame(width: 280)
            }

            utilityIconBtn(symbol: "gearshape", tooltip: "设置 (⌘,)", active: route == .settings) {
                route = .settings
            }
        }
        .padding(.horizontal, 5)
        .padding(.vertical, 3)
        .background(palette.bgCard, in: Capsule())
        .overlay(Capsule().strokeBorder(palette.borderCard, lineWidth: 1))
    }

    private func utilityIconBtn(symbol: String, tooltip: String, active: Bool, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Image(systemName: symbol)
                .font(.system(size: 13, weight: .medium))
                .foregroundStyle(active ? palette.accent : palette.textSecondary)
                .frame(width: 28, height: 28)
                .background(active ? palette.bgActive : Color.clear, in: Circle())
        }
        .buttonStyle(.plain)
        .help(tooltip)
    }

    // MARK: - Stage 1: Device Detail View (matches Windows `route.kind === "device"`)

    private func deviceDetailStage(_ dev: AccountDevice) -> some View {
        let isSelf = (dev.device_id == hostManager.localDeviceId)
        let busyOther = !isSelf && dev.isControlledByOther(localDeviceId: hostManager.localDeviceId)
        let quickItems = account.quickLaunches[dev.device_id] ?? []
        let forwardCount = (account.portForwardSpecs[dev.device_id]?.count ?? 0) + bridge.portForwards.count
        let isLaunching = (connectingDeviceId == dev.device_id)
        let isNudging = (nudgingDeviceId == dev.device_id)

        return ScrollView {
            VStack(alignment: .leading, spacing: 14) {
                // Title row
                HStack(spacing: 9) {
                    QStatusBadge(
                        state: busyOther ? .busy : (dev.online ? .online : .offline),
                        palette: palette
                    )
                    Text(dev.displayLabel)
                        .font(.system(size: 21, weight: .bold))
                        .foregroundStyle(palette.textPrimary)
                        .lineLimit(1)
                    if isSelf {
                        Text("本机")
                            .font(.system(size: 11, weight: .semibold))
                            .foregroundStyle(palette.accent)
                            .padding(.horizontal, 7)
                            .padding(.vertical, 2)
                            .background(palette.accentSoft, in: Capsule())
                    }
                    Spacer()

                    Button {
                        editDevice = dev
                    } label: {
                        Image(systemName: "ellipsis")
                            .font(.system(size: 13, weight: .semibold))
                            .foregroundStyle(palette.textSecondary)
                            .frame(width: 30, height: 30)
                            .background(palette.bgCard, in: Circle())
                            .overlay(Circle().strokeBorder(palette.borderCard, lineWidth: 1))
                    }
                    .buttonStyle(.plain)
                    .help("编辑设备信息")

                    Button {
                        Task { await account.toggleFavorite(device: dev) }
                    } label: {
                        Image(systemName: (dev.is_favorite == true) ? "star.fill" : "star")
                            .font(.system(size: 13, weight: .semibold))
                            .foregroundStyle((dev.is_favorite == true) ? Color(hex: 0xF59E0B) : palette.textSecondary)
                            .frame(width: 30, height: 30)
                            .background(palette.bgCard, in: Circle())
                            .overlay(Circle().strokeBorder(palette.borderCard, lineWidth: 1))
                    }
                    .buttonStyle(.plain)
                    .help((dev.is_favorite == true) ? "取消收藏" : "收藏此设备")
                }

                // Hero Wallpaper Card + 5-Action Capsule Strip
                VStack(spacing: 0) {
                    ZStack {
                        LinearGradient(
                            colors: [Color(hex: 0x0B1528), Color(hex: 0x102B63), Color(hex: 0x091736)],
                            startPoint: .topLeading,
                            endPoint: .bottomTrailing
                        )
                        RadialGradient(
                            colors: [Color(hex: 0x5CB8FF, alpha: 0.72), Color.clear],
                            center: UnitPoint(x: 0.26, y: 0.32),
                            startRadius: 10,
                            endRadius: 240
                        )
                        RadialGradient(
                            colors: [Color(hex: 0x1C64F2, alpha: 0.78), Color.clear],
                            center: UnitPoint(x: 0.75, y: 0.68),
                            startRadius: 10,
                            endRadius: 260
                        )

                        if let b64 = dev.wallpaper_b64, let img = qDecodeDataUriImage(b64) {
                            Image(nsImage: img)
                                .resizable()
                                .aspectRatio(contentMode: .fill)
                            Color.black.opacity(0.24)
                        }

                        // Central CTA
                        if isSelf {
                            if isLocalControlled {
                                Button {
                                    controlledExpanded = true
                                } label: {
                                    HStack(spacing: 6) {
                                        Image(systemName: "display")
                                        Text("本机被控中 · 查看并管理")
                                        Image(systemName: "chevron.right")
                                    }
                                    .font(.system(size: 13.5, weight: .semibold))
                                    .foregroundStyle(.white)
                                    .padding(.horizontal, 18)
                                    .padding(.vertical, 10)
                                    .background(palette.accent, in: Capsule())
                                }
                                .buttonStyle(.plain)
                            } else {
                                HStack(spacing: 6) {
                                    Image(systemName: "display")
                                    Text("本机设备 · 不支持自己控制自己")
                                }
                                .font(.system(size: 13, weight: .medium))
                                .foregroundStyle(.white.opacity(0.92))
                                .padding(.horizontal, 16)
                                .padding(.vertical, 9)
                                .background(Color.black.opacity(0.42), in: Capsule())
                            }
                        } else if busyOther {
                            HStack(spacing: 10) {
                                Text("正在被「\(dev.controllerDisplayName)」控制")
                                    .font(.system(size: 12.5, weight: .medium))
                                    .foregroundStyle(.white)
                                    .padding(.horizontal, 14)
                                    .padding(.vertical, 8)
                                    .background(Color.black.opacity(0.48), in: Capsule())

                                Button {
                                    nudgeController(dev)
                                } label: {
                                    HStack(spacing: 5) {
                                        Image(systemName: "bell.fill")
                                            .font(.system(size: 11.5))
                                        Text(isNudging ? "已发送提醒" : "提醒对方")
                                            .font(.system(size: 13, weight: .semibold))
                                    }
                                    .foregroundStyle(.white)
                                    .padding(.horizontal, 14)
                                    .padding(.vertical, 8)
                                    .background(Color(hex: 0xF59E0B), in: Capsule())
                                }
                                .buttonStyle(.plain)
                                .disabled(isNudging)

                                Button {
                                    confirmTakeoverDevice = dev
                                } label: {
                                    Text("强制接管")
                                        .font(.system(size: 13, weight: .semibold))
                                        .foregroundStyle(.white)
                                        .padding(.horizontal, 16)
                                        .padding(.vertical, 8)
                                        .background(Color(hex: 0xDC2626), in: Capsule())
                                }
                                .buttonStyle(.plain)
                            }
                        } else if dev.online {
                            Button {
                                launchRemote(targetId: dev.device_id, name: dev.displayLabel, viewOnly: false)
                            } label: {
                                HStack(spacing: 7) {
                                    if isLaunching {
                                        ProgressView().controlSize(.small).tint(.white)
                                    } else {
                                        Image(systemName: "play.fill").font(.system(size: 11.5))
                                    }
                                    Text(isLaunching ? "正在连接" : "进入桌面")
                                        .font(.system(size: 14, weight: .semibold))
                                    if !isLaunching {
                                        Image(systemName: "chevron.right").font(.system(size: 12, weight: .semibold))
                                    }
                                }
                                .foregroundStyle(.white)
                                .padding(.horizontal, 22)
                                .padding(.vertical, 10)
                                .background(palette.accent, in: Capsule())
                                .shadow(color: palette.accent.opacity(0.45), radius: 14, y: 6)
                            }
                            .buttonStyle(.plain)
                            .disabled(isLaunching)
                        } else if let mac = dev.mac_address, !mac.isEmpty {
                            Button {
                                triggerWol(for: dev)
                            } label: {
                                HStack(spacing: 6) {
                                    Image(systemName: "power")
                                        .font(.system(size: 12.5, weight: .semibold))
                                    Text("局域网唤醒 (WoL)")
                                        .font(.system(size: 13.5, weight: .semibold))
                                }
                                .foregroundStyle(.white)
                                .padding(.horizontal, 20)
                                .padding(.vertical, 10)
                                .background(palette.accent, in: Capsule())
                                .shadow(color: palette.accent.opacity(0.4), radius: 12, y: 5)
                            }
                            .buttonStyle(.plain)
                        } else {
                            Text("设备离线")
                                .font(.system(size: 13, weight: .medium))
                                .foregroundStyle(.white.opacity(0.75))
                                .padding(.horizontal, 18)
                                .padding(.vertical, 9)
                                .background(Color.black.opacity(0.4), in: Capsule())
                        }

                        // Bottom-right screen resolution tag
                        if let screen = dev.hardware?.screen, !screen.isEmpty {
                            VStack {
                                Spacer()
                                HStack {
                                    Spacer()
                                    HStack(spacing: 5) {
                                        Image(systemName: "display").font(.system(size: 11))
                                        Text(screen).font(.system(size: 11.5, weight: .medium))
                                    }
                                    .foregroundStyle(.white.opacity(0.9))
                                    .padding(.horizontal, 10)
                                    .padding(.vertical, 4)
                                    .background(Color.black.opacity(0.45), in: Capsule())
                                    .padding(12)
                                }
                            }
                        }
                    }
                    .frame(height: 256)
                    .clipped()
                    .contentShape(Rectangle())
                    .onTapGesture {
                        if !isSelf && dev.online && !busyOther && !isLaunching {
                            launchRemote(targetId: dev.device_id, name: dev.displayLabel, viewOnly: false)
                        }
                    }

                    // 5-Action Strip: 文件传输 / 仅观看 / 终端 / 端口映射 / 更多功能 (1:1 aligned with App.tsx)
                    HStack(spacing: 8) {
                        heroActionButton(title: "文件传输", symbol: "folder", disabled: !dev.online || isSelf) {
                            fileTransferDeviceId = dev.device_id
                            route = .files(dev.device_id)
                        }
                        heroActionButton(title: "仅观看", symbol: "eye", disabled: !dev.online || isSelf) {
                            launchRemote(targetId: dev.device_id, name: dev.displayLabel, viewOnly: true)
                        }
                        heroActionButton(title: "终端", symbol: "terminal", disabled: !dev.online || isSelf) {
                            openTerminal(for: dev, sessionId: QlinkBridge.defaultPtySessionId)
                        }
                        heroActionButton(title: "端口映射", symbol: "network", badgeCount: forwardCount, disabled: isSelf) {
                            portForwardDevice = dev
                        }
                        heroActionButton(title: "更多功能", symbol: "sparkles", disabled: isSelf) {
                            moreToolsDevice = dev
                        }
                    }
                    .padding(.horizontal, 12)
                    .padding(.vertical, 10)
                    .background(palette.bgCard)
                }
                .clipShape(RoundedRectangle(cornerRadius: 18, style: .continuous))
                .overlay(
                    RoundedRectangle(cornerRadius: 18, style: .continuous)
                        .strokeBorder(palette.borderCard, lineWidth: 1)
                )
                .shadow(color: palette.shadowCard, radius: 14, y: 5)

                // Quick Launch Section
                VStack(alignment: .leading, spacing: 8) {
                    Text("快速启动")
                        .font(.system(size: 12.5, weight: .semibold))
                        .foregroundStyle(palette.textSecondary)

                    if quickItems.isEmpty {
                        Button {
                            quickLaunchDevice = dev
                        } label: {
                            HStack(spacing: 8) {
                                Image(systemName: "plus")
                                    .font(.system(size: 13, weight: .semibold))
                                Text("添加快捷启动项")
                                    .font(.system(size: 13, weight: .medium))
                            }
                            .foregroundStyle(palette.textSecondary)
                            .frame(maxWidth: .infinity)
                            .frame(height: 46)
                            .background(palette.bgCard, in: RoundedRectangle(cornerRadius: 13, style: .continuous))
                            .overlay(
                                RoundedRectangle(cornerRadius: 13, style: .continuous)
                                    .strokeBorder(palette.borderCard, style: StrokeStyle(lineWidth: 1, dash: [4, 4]))
                            )
                        }
                        .buttonStyle(.plain)
                    } else {
                        LazyVGrid(columns: [GridItem(.flexible()), GridItem(.flexible()), GridItem(.flexible())], spacing: 9) {
                            ForEach(quickItems) { item in
                                HStack(spacing: 8) {
                                    quickLaunchIcon(item)
                                    VStack(alignment: .leading, spacing: 1) {
                                        Text(item.name)
                                            .font(.system(size: 12.5, weight: .medium))
                                            .foregroundStyle(palette.textPrimary)
                                            .lineLimit(1)
                                        if !item.param.isEmpty {
                                            Text(item.param)
                                                .font(.system(size: 10.5, design: .monospaced))
                                                .foregroundStyle(palette.textTertiary)
                                                .lineLimit(1)
                                        }
                                    }
                                    Spacer()
                                    Button {
                                        let next = quickItems.filter { $0.id != item.id }
                                        account.saveQuickLaunch(for: dev.device_id, items: next)
                                    } label: {
                                        Image(systemName: "xmark")
                                            .font(.system(size: 10))
                                            .foregroundStyle(palette.textTertiary)
                                    }
                                    .buttonStyle(.plain)
                                }
                                .padding(.horizontal, 11)
                                .frame(height: 44)
                                .background(palette.bgCard, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                                .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).strokeBorder(palette.borderCard, lineWidth: 1))
                                .contentShape(Rectangle())
                                .onTapGesture {
                                    runQuickLaunch(item, on: dev)
                                }
                            }

                            Button {
                                quickLaunchDevice = dev
                            } label: {
                                Label("添加", systemImage: "plus")
                                    .font(.system(size: 12.5, weight: .medium))
                                    .foregroundStyle(palette.textSecondary)
                                    .frame(maxWidth: .infinity)
                                    .frame(height: 44)
                                    .background(palette.bgSubtle, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                            }
                            .buttonStyle(.plain)
                        }
                    }
                }

                // Compact Hardware Specs Card (2×3 Grid)
                let hw = dev.hardware
                VStack(alignment: .leading, spacing: 10) {
                    HStack {
                        Text("设备配置")
                            .font(.system(size: 13, weight: .semibold))
                            .foregroundStyle(palette.textPrimary)
                        Spacer()
                        Button {
                            NSPasteboard.general.clearContents()
                            NSPasteboard.general.setString(dev.short_id ?? dev.device_id, forType: .string)
                            account.showToast("已复制设备编号")
                        } label: {
                            Text("ID \(dev.formattedShortId)")
                                .font(.system(size: 12, design: .monospaced))
                                .foregroundStyle(palette.textSecondary)
                        }
                        .buttonStyle(.plain)
                        .help("点击复制设备编号")
                    }

                    LazyVGrid(columns: [GridItem(.flexible()), GridItem(.flexible()), GridItem(.flexible())], spacing: 8) {
                        hwCell(label: "处理器", value: hw?.cpu ?? "等待上报")
                        hwCell(label: "显卡", value: hw?.gpu ?? "等待上报")
                        hwCell(label: "内存", value: hw?.ram_gb.map { "\($0) GB" } ?? "—")
                        hwCell(label: "显示器", value: hw?.screen ?? "—")
                        hwCell(label: "系统", value: hw?.os_version ?? dev.os_name)
                        hwCell(label: "局域网", value: hw?.lan_ip ?? "—")
                    }
                }
                .padding(.horizontal, 15)
                .padding(.vertical, 13)
                .background(palette.bgCard, in: RoundedRectangle(cornerRadius: 18, style: .continuous))
                .overlay(RoundedRectangle(cornerRadius: 18, style: .continuous).strokeBorder(palette.borderCard, lineWidth: 1))
            }
            .padding(.horizontal, 24)
            .padding(.bottom, 22)
        }
    }

    @ViewBuilder
    private func quickLaunchIcon(_ item: MacQuickLaunchItem) -> some View {
        if item.kind == "app", let b64 = item.icon, let img = qDecodeDataUriImage(b64) {
            Image(nsImage: img)
                .resizable()
                .aspectRatio(contentMode: .fit)
                .frame(width: 18, height: 18)
                .clipShape(RoundedRectangle(cornerRadius: 4, style: .continuous))
        } else {
            let sym: String = {
                switch item.kind {
                case "privacy": return "eye.slash"
                case "view_only": return "eye"
                case "gamepad": return "gamecontroller"
                case "shell": return "terminal"
                case "files": return "folder"
                case "forward": return "network"
                case "app": return "app.badge"
                default: return "play.fill"
                }
            }()
            Image(systemName: sym)
                .font(.system(size: 13))
                .foregroundStyle(palette.accent)
        }
    }

    private func heroActionButton(
        title: String,
        symbol: String,
        badgeCount: Int = 0,
        disabled: Bool,
        action: @escaping () -> Void
    ) -> some View {
        Button(action: action) {
            HStack(spacing: 5) {
                Image(systemName: symbol)
                    .font(.system(size: 13))
                Text(title)
                    .font(.system(size: 12.5, weight: .medium))
                    .lineLimit(1)
                if badgeCount > 0 {
                    Text("\(badgeCount)")
                        .font(.system(size: 10, weight: .bold))
                        .foregroundStyle(.white)
                        .padding(.horizontal, 5)
                        .padding(.vertical, 1)
                        .background(palette.accent, in: Capsule())
                }
            }
            .foregroundStyle(disabled ? palette.textTertiary : palette.textPrimary)
            .frame(maxWidth: .infinity)
            .frame(height: 36)
            .background(palette.bgSubtle, in: Capsule())
        }
        .buttonStyle(.plain)
        .disabled(disabled)
        .opacity(disabled ? 0.55 : 1.0)
    }

    private func hwCell(label: String, value: String) -> some View {
        VStack(alignment: .leading, spacing: 2) {
            Text(label)
                .font(.system(size: 11))
                .foregroundStyle(palette.textTertiary)
            Text(value)
                .font(.system(size: 12.5, weight: .medium))
                .foregroundStyle(palette.textPrimary)
                .lineLimit(1)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(.horizontal, 10)
        .padding(.vertical, 8)
        .background(palette.bgSubtle, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
    }

    // MARK: - Stage 2: All Devices View

    private var allDevicesStage: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 14) {
                HStack {
                    Text("全部设备")
                        .font(.system(size: 22, weight: .bold))
                        .foregroundStyle(palette.textPrimary)
                    Spacer()
                    if account.devices.count > 2 {
                        HStack(spacing: 6) {
                            Image(systemName: "magnifyingglass")
                                .font(.system(size: 12))
                                .foregroundStyle(palette.textTertiary)
                            TextField("搜索设备...", text: $deviceQuery)
                                .textFieldStyle(.plain)
                                .font(.system(size: 12.5))
                                .frame(width: 150)
                            if !deviceQuery.isEmpty {
                                Button { deviceQuery = "" } label: {
                                    Image(systemName: "xmark.circle.fill")
                                        .font(.system(size: 12))
                                        .foregroundStyle(palette.textTertiary)
                                }
                                .buttonStyle(.plain)
                            }
                        }
                        .padding(.horizontal, 10)
                        .padding(.vertical, 6)
                        .background(palette.bgCard, in: Capsule())
                        .overlay(Capsule().strokeBorder(palette.borderCard, lineWidth: 1))
                    }
                }

                // Group: 电脑
                Button {
                    withAnimation(.easeOut(duration: 0.18)) { pcGroupOpen.toggle() }
                } label: {
                    HStack(spacing: 6) {
                        Image(systemName: "chevron.down")
                            .font(.system(size: 11, weight: .semibold))
                            .rotationEffect(.degrees(pcGroupOpen ? 0 : -90))
                        Text("电脑 \(pcDevices.count)")
                            .font(.system(size: 13, weight: .semibold))
                    }
                    .foregroundStyle(palette.textSecondary)
                }
                .buttonStyle(.plain)

                if pcGroupOpen {
                    if account.isLoadingDevices && !account.devicesLoaded {
                        HStack(spacing: 8) {
                            ProgressView().controlSize(.small)
                            Text("正在加载账号下的设备列表...")
                                .font(.system(size: 13))
                                .foregroundStyle(palette.textSecondary)
                        }
                        .frame(maxWidth: .infinity)
                        .padding(.vertical, 24)
                        .background(palette.bgCard, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
                    } else if let err = account.devicesError, account.devices.isEmpty {
                        VStack(spacing: 8) {
                            Text("设备列表加载失败：\(err)")
                                .font(.system(size: 12.5))
                                .foregroundStyle(palette.red)
                            Button("立即重试") {
                                Task { await account.refreshDevices(silent: false, retryCount: 2) }
                            }
                            .buttonStyle(.borderedProminent)
                            .controlSize(.small)
                        }
                        .frame(maxWidth: .infinity)
                        .padding(.vertical, 20)
                        .background(palette.bgCard, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
                    } else if pcDevices.isEmpty {
                        Text("暂无已绑定的电脑设备")
                            .font(.system(size: 13))
                            .foregroundStyle(palette.textTertiary)
                            .frame(maxWidth: .infinity)
                            .padding(.vertical, 24)
                            .background(palette.bgCard, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
                    } else {
                        VStack(spacing: 8) {
                            ForEach(pcDevices) { dev in
                                allDeviceRow(dev, isMobile: false)
                            }
                        }
                    }
                }

                // Group: 手机/平板
                if !mobileDevices.isEmpty {
                    Button {
                        withAnimation(.easeOut(duration: 0.18)) { mobileGroupOpen.toggle() }
                    } label: {
                        HStack(spacing: 6) {
                            Image(systemName: "chevron.down")
                                .font(.system(size: 11, weight: .semibold))
                                .rotationEffect(.degrees(mobileGroupOpen ? 0 : -90))
                            Text("手机/平板 \(mobileDevices.count)")
                                .font(.system(size: 13, weight: .semibold))
                        }
                        .foregroundStyle(palette.textSecondary)
                    }
                    .buttonStyle(.plain)
                    .padding(.top, 6)

                    if mobileGroupOpen {
                        VStack(spacing: 8) {
                            ForEach(mobileDevices) { dev in
                                allDeviceRow(dev, isMobile: true)
                            }
                        }
                    }
                }
            }
            .padding(.horizontal, 24)
            .padding(.bottom, 24)
        }
    }

    private func allDeviceRow(_ dev: AccountDevice, isMobile: Bool) -> some View {
        let isSelf = (dev.device_id == hostManager.localDeviceId)
        let busyOther = !isSelf && dev.isControlledByOther(localDeviceId: hostManager.localDeviceId)
        let confirmingDel = (confirmDeleteMobileId == dev.device_id)
        return HStack(spacing: 12) {
            QOsTileIcon(osName: dev.os_name, online: dev.online, size: 36)

            VStack(alignment: .leading, spacing: 3) {
                HStack(spacing: 7) {
                    Text(dev.displayLabel)
                        .font(.system(size: 14, weight: .semibold))
                        .foregroundStyle(palette.textPrimary)
                    if isSelf {
                        Text("本机")
                            .font(.system(size: 10.5, weight: .semibold))
                            .foregroundStyle(palette.accent)
                            .padding(.horizontal, 6)
                            .padding(.vertical, 1.5)
                            .background(palette.accentSoft, in: Capsule())
                    } else {
                        QStatusBadge(state: busyOther ? .busy : (dev.online ? .online : .offline), palette: palette)
                    }
                }
                Text(dev.formattedShortId)
                    .font(.system(size: 11.5, design: .monospaced))
                    .foregroundStyle(palette.textTertiary)
            }

            Spacer()

            if busyOther {
                Button {
                    nudgeController(dev)
                } label: {
                    Label(nudgingDeviceId == dev.device_id ? "已提醒" : "提醒对方", systemImage: "bell")
                }
                .buttonStyle(.bordered)
                .controlSize(.small)
                .disabled(nudgingDeviceId == dev.device_id)
            }

            if isMobile {
                if confirmingDel {
                    Button("确认移除", role: .destructive) {
                        confirmDeleteMobileId = nil
                        Task { await account.unbindDevice(device: dev) }
                    }
                    .buttonStyle(.borderedProminent)
                    .tint(palette.red)
                    .controlSize(.small)

                    Button("取消") { confirmDeleteMobileId = nil }
                        .buttonStyle(.bordered)
                        .controlSize(.small)
                } else {
                    Button("文件传输") {
                        fileTransferDeviceId = dev.device_id
                        route = .files(dev.device_id)
                    }
                    .buttonStyle(.bordered)
                    .controlSize(.small)
                    .disabled(!dev.online)

                    Button { inspectDevice = dev } label: {
                        Image(systemName: "info.circle")
                            .font(.system(size: 15))
                            .foregroundStyle(palette.textSecondary)
                    }
                    .buttonStyle(.plain)

                    Button { editDevice = dev } label: {
                        Image(systemName: "pencil")
                            .font(.system(size: 14))
                            .foregroundStyle(palette.textSecondary)
                    }
                    .buttonStyle(.plain)

                    Button { confirmDeleteMobileId = dev.device_id } label: {
                        Image(systemName: "trash")
                            .font(.system(size: 14))
                            .foregroundStyle(palette.textTertiary)
                    }
                    .buttonStyle(.plain)
                }
            } else {
                Button {
                    inspectDevice = dev
                } label: {
                    Image(systemName: "info.circle")
                        .font(.system(size: 15))
                        .foregroundStyle(palette.textSecondary)
                }
                .buttonStyle(.plain)
                .help("查看设备配置信息")

                if !isSelf {
                    Image(systemName: "chevron.right")
                        .font(.system(size: 12, weight: .semibold))
                        .foregroundStyle(palette.textTertiary)
                }
            }
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 11)
        .background(palette.bgCard, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 14, style: .continuous).strokeBorder(palette.borderCard, lineWidth: 1))
        .contentShape(Rectangle())
        .onTapGesture {
            if !isMobile {
                route = .device(dev.device_id)
            }
        }
    }

    // MARK: - Stage 3: Dual-Pane File Transfer View

    private func filesStage(initialDeviceId: String?) -> some View {
        let activeId = initialDeviceId ?? (fileTransferDeviceId.isEmpty ? nil : fileTransferDeviceId)
        return MacFileTransferView(
            bridge: bridge,
            account: account,
            hostManager: hostManager,
            palette: palette,
            initialDeviceId: activeId,
            isCompactDrawer: false
        )
        .padding(.horizontal, 24)
        .padding(.bottom, 20)
    }

    // MARK: - Stage 4: Remote Assist View

    private var assistStage: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 14) {
                Text("远程协助")
                    .font(.system(size: 22, weight: .bold))
                    .foregroundStyle(palette.textPrimary)

                // Card 1: 本设备
                VStack(spacing: 0) {
                    HStack {
                        Text("本设备")
                            .font(.system(size: 15, weight: .semibold))
                            .foregroundStyle(palette.textPrimary)
                        Spacer()
                        HStack(spacing: 10) {
                            Text("允许他人远程协助")
                                .font(.system(size: 13))
                                .foregroundStyle(palette.textSecondary)
                            Toggle("", isOn: Binding(
                                get: { hostManager.isHosting && hostManager.allowRemoteAssist },
                                set: { enabled in
                                    if enabled {
                                        hostManager.allowRemoteAssist = true
                                        if account.assistAuthMode == "custom_fixed", !account.customAssistCode.isEmpty {
                                            hostManager.setCustomAssistCode(account.customAssistCode)
                                        }
                                        if !hostManager.isHosting {
                                            hostManager.startHosting(hubHttp: account.hubHttp, deviceName: account.localDeviceName)
                                        } else {
                                            hostManager.applyPolicyFlags()
                                        }
                                        account.showToast("已允许他人远程协助")
                                    } else {
                                        hostManager.allowRemoteAssist = false
                                        hostManager.applyPolicyFlags()
                                        account.showToast("已暂停他人远程协助")
                                    }
                                }
                            ))
                            .toggleStyle(.switch)
                            .labelsHidden()
                        }
                    }
                    .padding(.horizontal, 18)
                    .padding(.vertical, 14)

                    Divider().overlay(palette.borderHairline)

                    HStack(alignment: .top, spacing: 24) {
                        VStack(alignment: .leading, spacing: 6) {
                            Text("本设备ID")
                                .font(.system(size: 12.5))
                                .foregroundStyle(palette.textSecondary)
                            Button {
                                let raw = selfDevice?.short_id ?? hostManager.localDeviceId
                                NSPasteboard.general.clearContents()
                                NSPasteboard.general.setString(qFormatShortId(raw), forType: .string)
                                account.showToast("已复制本机设备 ID")
                            } label: {
                                Text(selfDevice?.formattedShortId ?? hostManager.localDeviceId)
                                    .font(.system(size: 22, weight: .bold, design: .monospaced))
                                    .foregroundStyle(palette.textPrimary)
                                    .lineLimit(1)
                                    .minimumScaleFactor(0.7)
                            }
                            .buttonStyle(.plain)
                            .help("点击复制设备 ID")

                            Text(hostManager.hostStateText)
                                .font(.system(size: 11.5))
                                .foregroundStyle(hostManager.isHosting ? palette.greenText : palette.textTertiary)
                        }
                        .frame(maxWidth: .infinity, alignment: .leading)

                        VStack(alignment: .leading, spacing: 6) {
                            HStack(spacing: 6) {
                                Text("验证方式：")
                                    .font(.system(size: 12.5))
                                    .foregroundStyle(palette.textSecondary)
                                Picker("", selection: $account.assistAuthMode) {
                                    Text("临时验证码").tag("temp_only")
                                    Text("使用固定安全码").tag("custom_fixed")
                                }
                                .labelsHidden()
                                .frame(width: 132)
                                .onChange(of: account.assistAuthMode) { mode in
                                    if mode == "custom_fixed" {
                                        if !account.customAssistCode.isEmpty {
                                            hostManager.setCustomAssistCode(account.customAssistCode)
                                            account.showToast("已切换至自定义固定安全码")
                                        } else {
                                            route = .accountSecurity
                                            account.showToast("请先配置固定安全码")
                                        }
                                    } else {
                                        hostManager.refreshAssistCode()
                                        account.showToast("已切换为临时验证码")
                                    }
                                }
                            }

                            HStack(spacing: 10) {
                                Text(showAssistCode ? hostManager.assistCode : "••••••")
                                    .font(.system(size: 22, weight: .bold, design: .monospaced))
                                    .tracking(2)
                                    .foregroundStyle(palette.textPrimary)

                                HStack(spacing: 4) {
                                    Button {
                                        showAssistCode.toggle()
                                    } label: {
                                        Image(systemName: showAssistCode ? "eye" : "eye.slash")
                                            .font(.system(size: 13))
                                            .foregroundStyle(palette.textSecondary)
                                            .frame(width: 26, height: 26)
                                    }
                                    .buttonStyle(.plain)

                                    Button {
                                        hostManager.refreshAssistCode()
                                        account.showToast("已刷新临时验证码")
                                    } label: {
                                        Image(systemName: "arrow.clockwise")
                                            .font(.system(size: 12.5))
                                            .foregroundStyle(palette.textSecondary)
                                            .frame(width: 26, height: 26)
                                    }
                                    .buttonStyle(.plain)

                                    Button {
                                        route = .accountSecurity
                                    } label: {
                                        Image(systemName: "gearshape")
                                            .font(.system(size: 12.5))
                                            .foregroundStyle(palette.textSecondary)
                                            .frame(width: 26, height: 26)
                                    }
                                    .buttonStyle(.plain)
                                }

                                Spacer()

                                Button {
                                    let idStr = selfDevice?.formattedShortId ?? hostManager.localDeviceId
                                    let invite = "我邀请你使用 Qlink 远程协助\n设备ID：\(idStr)\n验证码：\(hostManager.assistCode)"
                                    NSPasteboard.general.clearContents()
                                    NSPasteboard.general.setString(invite, forType: .string)
                                    copiedAssist = true
                                    account.showToast("已复制协助邀请")
                                    DispatchQueue.main.asyncAfter(deadline: .now() + 1.8) { copiedAssist = false }
                                } label: {
                                    HStack(spacing: 5) {
                                        Image(systemName: copiedAssist ? "checkmark" : "doc.on.doc")
                                            .font(.system(size: 11.5))
                                            .foregroundStyle(copiedAssist ? palette.green : palette.textPrimary)
                                        Text(copiedAssist ? "已复制" : "复制并分享")
                                            .font(.system(size: 12.5, weight: .medium))
                                    }
                                    .padding(.horizontal, 12)
                                    .padding(.vertical, 6)
                                    .background(palette.bgSubtle, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                                }
                                .buttonStyle(.plain)
                            }

                            Text(account.assistAuthMode == "custom_fixed" ? "当前为固定安全码" : "点击刷新可更换验证码")
                                .font(.system(size: 11.5))
                                .foregroundStyle(palette.textTertiary)
                        }
                        .frame(maxWidth: .infinity, alignment: .leading)
                    }
                    .padding(18)

                    if !hostManager.screenRecordingGranted || !hostManager.accessibilityGranted {
                        Divider().overlay(palette.borderHairline)
                        HStack(spacing: 10) {
                            Image(systemName: "exclamationmark.triangle.fill")
                                .font(.system(size: 12.5))
                                .foregroundStyle(palette.orange)
                            Text("macOS 被控需授权：\([!hostManager.screenRecordingGranted ? "屏幕录制" : nil, !hostManager.accessibilityGranted ? "辅助功能" : nil].compactMap { $0 }.joined(separator: "、"))")
                                .font(.system(size: 12))
                                .foregroundStyle(palette.textSecondary)
                            Spacer()
                            if !hostManager.screenRecordingGranted {
                                Button("授权录屏") { hostManager.requestScreenRecordingPermission() }
                                    .buttonStyle(.bordered)
                                    .controlSize(.mini)
                            }
                            if !hostManager.accessibilityGranted {
                                Button("授权辅助功能") { hostManager.requestAccessibilityPermission() }
                                    .buttonStyle(.bordered)
                                    .controlSize(.mini)
                            }
                            Button("刷新") { hostManager.refreshPermissions() }
                                .buttonStyle(.plain)
                                .font(.system(size: 11.5))
                                .foregroundStyle(palette.accent)
                        }
                        .padding(.horizontal, 18)
                        .padding(.vertical, 9)
                        .background(palette.orangeSoft.opacity(0.6))
                    }
                }
                .background(palette.bgCard, in: RoundedRectangle(cornerRadius: 20, style: .continuous))
                .overlay(RoundedRectangle(cornerRadius: 20, style: .continuous).strokeBorder(palette.borderCard, lineWidth: 1))

                // Clipboard Invite Detection Banner
                if let inv = detectedInvite {
                    HStack(spacing: 10) {
                        Image(systemName: "link")
                            .foregroundStyle(palette.accent)
                        Text("检测到剪贴板协助邀请：ID \(qFormatShortId(inv.deviceId))\(inv.code != nil ? "（含验证码）" : "")")
                            .font(.system(size: 13, weight: .medium))
                            .foregroundStyle(palette.textPrimary)
                        Spacer()
                        Button("一键填入") {
                            partnerId = qFormatShortId(inv.deviceId)
                            if let c = inv.code { partnerCode = c }
                            dismissedInviteId = inv.deviceId
                            detectedInvite = nil
                            account.showToast("已填入伙伴设备信息")
                        }
                        .buttonStyle(.borderedProminent)
                        .controlSize(.small)
                        Button {
                            dismissedInviteId = inv.deviceId
                            detectedInvite = nil
                        } label: {
                            Image(systemName: "xmark")
                                .font(.system(size: 12))
                                .foregroundStyle(palette.textTertiary)
                        }
                        .buttonStyle(.plain)
                    }
                    .padding(.horizontal, 14)
                    .padding(.vertical, 10)
                    .background(palette.accentSoft, in: RoundedRectangle(cornerRadius: 13, style: .continuous))
                }

                // Card 2: 远控伙伴设备
                VStack(alignment: .leading, spacing: 0) {
                    VStack(alignment: .leading, spacing: 3) {
                        Text("远控伙伴设备")
                            .font(.system(size: 15, weight: .semibold))
                            .foregroundStyle(palette.textPrimary)
                        Text("输入对方设备 ID 与验证码发起连接（支持直接粘贴邀请文本）")
                            .font(.system(size: 12))
                            .foregroundStyle(palette.textSecondary)
                    }
                    .padding(.horizontal, 18)
                    .padding(.vertical, 14)

                    Divider().overlay(palette.borderHairline)

                    VStack(alignment: .leading, spacing: 10) {
                        Text("伙伴设备 ID")
                            .font(.system(size: 12.5))
                            .foregroundStyle(palette.textSecondary)

                        HStack(spacing: 10) {
                            TextField("请输入设备ID", text: $partnerId)
                                .textFieldStyle(.roundedBorder)
                                .font(.system(size: 13.5, design: .monospaced))
                                .frame(minWidth: 190, maxWidth: 240)
                                .onChange(of: partnerId) { val in
                                    if val.count > 14, let parsed = qParseAssistInvite(val, selfShortId: selfDevice?.short_id, selfDeviceId: hostManager.localDeviceId) {
                                        partnerId = qFormatShortId(parsed.deviceId)
                                        if let c = parsed.assistCode { partnerCode = c }
                                        account.showToast("已自动识别并填入设备 ID 与验证码")
                                    }
                                }
                                .onSubmit { connectPartner(viewOnly: false) }

                            TextField("验证码（可选）", text: $partnerCode)
                                .textFieldStyle(.roundedBorder)
                                .font(.system(size: 13.5, design: .monospaced))
                                .frame(width: 145)
                                .onSubmit { connectPartner(viewOnly: false) }

                            Button {
                                connectPartner(viewOnly: false)
                            } label: {
                                Text("连接")
                                    .font(.system(size: 13.5, weight: .semibold))
                                    .foregroundStyle(.white)
                                    .frame(minWidth: 96, minHeight: 34)
                                    .background(
                                        RoundedRectangle(cornerRadius: 9, style: .continuous)
                                            .fill(partnerId.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? palette.accent.opacity(0.45) : palette.accent)
                                    )
                            }
                            .buttonStyle(.plain)
                            .disabled(partnerId.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)

                            Button {
                                connectPartner(viewOnly: true)
                            } label: {
                                HStack(spacing: 5) {
                                    Image(systemName: "eye").font(.system(size: 12.5))
                                    Text("仅观看").font(.system(size: 13, weight: .medium))
                                }
                                .foregroundStyle(palette.textPrimary)
                                .padding(.horizontal, 12)
                                .frame(height: 34)
                                .background(palette.bgSubtle, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
                            }
                            .buttonStyle(.plain)
                            .disabled(partnerId.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                        }

                        Divider().overlay(palette.borderHairline).padding(.top, 6)
                        HStack {
                            Spacer()
                            Button("最近连接 (\(account.recentConnections.count))") {
                                withAnimation(.easeOut(duration: 0.18)) { assistShowRecent.toggle() }
                            }
                            .buttonStyle(.plain)
                            .font(.system(size: 13, weight: assistShowRecent ? .bold : .medium))
                            .foregroundStyle(palette.accent)
                            Spacer()
                        }

                        if assistShowRecent {
                            if account.recentConnections.isEmpty {
                                Text("暂无最近连接记录")
                                    .font(.system(size: 12.5))
                                    .foregroundStyle(palette.textTertiary)
                                    .frame(maxWidth: .infinity)
                                    .padding(.vertical, 10)
                            } else {
                                VStack(spacing: 7) {
                                    ForEach(account.recentConnections) { rc in
                                        HStack {
                                            VStack(alignment: .leading, spacing: 2) {
                                                Text(rc.displayName)
                                                    .font(.system(size: 13, weight: .medium))
                                                    .foregroundStyle(palette.textPrimary)
                                                Text(qFormatShortId(rc.deviceId))
                                                    .font(.system(size: 11.5, design: .monospaced))
                                                    .foregroundStyle(palette.textTertiary)
                                            }
                                            Spacer()
                                            Button("连接") {
                                                partnerId = qFormatShortId(rc.deviceId)
                                                if let c = rc.assistCode { partnerCode = c }
                                                launchRemote(targetId: rc.deviceId, name: rc.displayName, assistCode: rc.assistCode, viewOnly: false)
                                            }
                                            .buttonStyle(.borderedProminent)
                                            .controlSize(.small)
                                            Button {
                                                account.removeRecent(deviceId: rc.deviceId)
                                            } label: {
                                                Image(systemName: "trash")
                                                    .font(.system(size: 12))
                                                    .foregroundStyle(palette.textTertiary)
                                            }
                                            .buttonStyle(.plain)
                                        }
                                        .padding(.horizontal, 12)
                                        .padding(.vertical, 8)
                                        .background(palette.bgSubtle, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                                    }
                                }
                            }
                        }
                    }
                    .padding(18)
                }
                .background(palette.bgCard, in: RoundedRectangle(cornerRadius: 20, style: .continuous))
                .overlay(RoundedRectangle(cornerRadius: 20, style: .continuous).strokeBorder(palette.borderCard, lineWidth: 1))
            }
            .padding(.horizontal, 24)
            .padding(.bottom, 24)
        }
    }

    // MARK: - Stage 5: Favorites View (with EmptyFavoritesIllustration)

    private var favoritesStage: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 14) {
                HStack {
                    Text("收藏设备")
                        .font(.system(size: 22, weight: .bold))
                        .foregroundStyle(palette.textPrimary)
                    Spacer()
                    Button("添加收藏设备") {
                        showAddFavModal = true
                    }
                    .buttonStyle(.bordered)
                    .controlSize(.small)
                }

                if totalFavorites == 0 {
                    VStack(spacing: 14) {
                        MacEmptyFavoritesIllustration(palette: palette)
                        Text("暂无收藏")
                            .font(.system(size: 14.5, weight: .semibold))
                            .foregroundStyle(palette.textSecondary)
                        Text("收藏常用电脑或伙伴设备，随时一键发起远控与协作")
                            .font(.system(size: 12))
                            .foregroundStyle(palette.textTertiary)
                    }
                    .frame(maxWidth: .infinity)
                    .padding(.vertical, 78)
                } else {
                    VStack(spacing: 8) {
                        ForEach(favoriteAccountDevices) { dev in
                            HStack(spacing: 12) {
                                QOsTileIcon(osName: dev.os_name, online: dev.online, size: 36)
                                VStack(alignment: .leading, spacing: 2) {
                                    HStack(spacing: 8) {
                                        Text(dev.displayLabel).font(.system(size: 14, weight: .semibold)).foregroundStyle(palette.textPrimary)
                                        QStatusBadge(state: dev.online ? .online : .offline, palette: palette)
                                    }
                                    Text(dev.formattedShortId).font(.system(size: 11.5, design: .monospaced)).foregroundStyle(palette.textTertiary)
                                }
                                Spacer()
                                Button("连接") {
                                    launchRemote(targetId: dev.device_id, name: dev.displayLabel, viewOnly: false)
                                }
                                .buttonStyle(.borderedProminent)
                                .controlSize(.small)
                                .disabled(!dev.online)

                                Button {
                                    Task { await account.toggleFavorite(device: dev) }
                                } label: {
                                    Image(systemName: "star.fill")
                                        .foregroundStyle(Color(hex: 0xF59E0B))
                                }
                                .buttonStyle(.plain)
                            }
                            .padding(.horizontal, 14)
                            .padding(.vertical, 11)
                            .background(palette.bgCard, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
                            .overlay(RoundedRectangle(cornerRadius: 14, style: .continuous).strokeBorder(palette.borderCard, lineWidth: 1))
                        }

                        ForEach(account.partnerFavorites) { pf in
                            HStack(spacing: 12) {
                                QOsTileIcon(osName: "windows", online: true, size: 36)
                                VStack(alignment: .leading, spacing: 2) {
                                    HStack(spacing: 8) {
                                        Text(pf.alias).font(.system(size: 14, weight: .semibold)).foregroundStyle(palette.textPrimary)
                                        Text("伙伴设备")
                                            .font(.system(size: 10.5, weight: .semibold))
                                            .foregroundStyle(palette.accent)
                                            .padding(.horizontal, 6)
                                            .padding(.vertical, 1.5)
                                            .background(palette.accentSoft, in: Capsule())
                                    }
                                    Text("ID \(qFormatShortId(pf.deviceId))\(pf.note.isEmpty ? "" : " · \(pf.note)")")
                                        .font(.system(size: 11.5, design: .monospaced))
                                        .foregroundStyle(palette.textTertiary)
                                }
                                Spacer()
                                Button("发起协助") {
                                    partnerId = qFormatShortId(pf.deviceId)
                                    route = .assist
                                    account.showToast("已填入伙伴设备 ID，输入验证码即可连接")
                                }
                                .buttonStyle(.borderedProminent)
                                .controlSize(.small)

                                Button {
                                    account.removePartnerFavorite(deviceId: pf.deviceId)
                                    account.showToast("已移除收藏设备")
                                } label: {
                                    Image(systemName: "trash")
                                        .foregroundStyle(palette.textTertiary)
                                }
                                .buttonStyle(.plain)
                            }
                            .padding(.horizontal, 14)
                            .padding(.vertical, 11)
                            .background(palette.bgCard, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
                            .overlay(RoundedRectangle(cornerRadius: 14, style: .continuous).strokeBorder(palette.borderCard, lineWidth: 1))
                        }
                    }
                }
            }
            .padding(.horizontal, 24)
            .padding(.bottom, 24)
        }
    }

    // MARK: - Expanded "本机被控中" Full Management Screen

    private var controlledExpandedView: some View {
        VStack(spacing: 0) {
            HStack {
                HStack(spacing: 8) {
                    QlinkBrandMark(size: 22, isDark: palette.isDark)
                    Text("Qlink")
                        .font(.system(size: 15, weight: .bold, design: .rounded))
                        .foregroundStyle(palette.textPrimary)
                    QChannelBadge(palette: palette) { onOpenDevMonitor() }
                }
                .padding(.leading, 76)
                Spacer()
                topUtilityPill
            }
            .padding(.horizontal, 20)
            .padding(.vertical, 12)

            ScrollView {
                VStack(alignment: .leading, spacing: 20) {
                    ZStack(alignment: .topTrailing) {
                        HStack(alignment: .center) {
                            VStack(alignment: .leading, spacing: 8) {
                                HStack(spacing: 12) {
                                    Text("本机被控中")
                                        .font(.system(size: 26, weight: .bold))
                                        .foregroundStyle(.white)
                                    if let start = hostManager.sessionStartedAt {
                                        Text(qFormatElapsedClock(since: start, now: nowTick))
                                            .font(.system(size: 14, weight: .semibold, design: .monospaced))
                                            .foregroundStyle(.white)
                                            .padding(.horizontal, 10)
                                            .padding(.vertical, 4)
                                            .background(Color.white.opacity(0.2), in: Capsule())
                                    }
                                }
                                Text("当前有 1 台设备正在控制此电脑（链路：\(hostManager.activeRoute)）")
                                    .font(.system(size: 13.5))
                                    .foregroundStyle(.white.opacity(0.88))
                            }
                            Spacer()
                            Button {
                                hostManager.kickCurrentSession()
                                Task { await account.forceDisconnectControlSession(targetDeviceId: hostManager.localDeviceId) }
                                controlledExpanded = false
                            } label: {
                                Text("断开所有远控")
                                    .font(.system(size: 13.5, weight: .semibold))
                                    .foregroundStyle(Color(hex: 0x1D4ED8))
                                    .padding(.horizontal, 18)
                                    .padding(.vertical, 10)
                                    .background(Color.white, in: Capsule())
                            }
                            .buttonStyle(.plain)
                        }
                        .padding(26)

                        Button {
                            controlledExpanded = false
                        } label: {
                            Image(systemName: "arrow.down.right.and.arrow.up.left")
                                .font(.system(size: 12, weight: .bold))
                                .foregroundStyle(.white.opacity(0.9))
                                .padding(8)
                                .background(Color.white.opacity(0.18), in: Circle())
                        }
                        .buttonStyle(.plain)
                        .padding(12)
                        .help("收起到侧边栏")
                    }
                    .background(
                        LinearGradient(
                            colors: [Color(hex: 0x2563EB), Color(hex: 0x3B82F6), Color(hex: 0x60A5FA)],
                            startPoint: .topLeading,
                            endPoint: .bottomTrailing
                        ),
                        in: RoundedRectangle(cornerRadius: 20, style: .continuous)
                    )

                    Text(hostManager.activeViewerSameAccount ? "本账号设备" : "正在控制本机的设备")
                        .font(.system(size: 13.5, weight: .semibold))
                        .foregroundStyle(palette.textSecondary)

                    if let name = hostManager.activeViewerName {
                        HStack(spacing: 14) {
                            QOsTileIcon(osName: hostManager.activeViewerPlatform, online: true, size: 40)
                            VStack(alignment: .leading, spacing: 4) {
                                Text(name)
                                    .font(.system(size: 15, weight: .semibold))
                                    .foregroundStyle(palette.textPrimary)
                                HStack(spacing: 10) {
                                    Text(hostManager.activeViewerSameAccount ? "远程控制" : "远程协助")
                                        .font(.system(size: 11.5, weight: .medium))
                                        .foregroundStyle(palette.accent)
                                        .padding(.horizontal, 8)
                                        .padding(.vertical, 2)
                                        .background(palette.accentSoft, in: Capsule())
                                    if let start = hostManager.sessionStartedAt {
                                        Text("连接时长 \(qFormatElapsedClock(since: start, now: nowTick))")
                                            .font(.system(size: 12))
                                            .foregroundStyle(palette.textSecondary)
                                    }
                                }
                            }
                            Spacer()
                            Button("断开远控", role: .destructive) {
                                hostManager.kickCurrentSession()
                                Task { await account.forceDisconnectControlSession(targetDeviceId: hostManager.localDeviceId) }
                                controlledExpanded = false
                            }
                            .buttonStyle(.bordered)
                        }
                        .padding(16)
                        .background(palette.bgCard, in: RoundedRectangle(cornerRadius: 16, style: .continuous))
                        .overlay(RoundedRectangle(cornerRadius: 16, style: .continuous).strokeBorder(palette.borderCard, lineWidth: 1))
                    }
                }
                .padding(.horizontal, 28)
                .padding(.vertical, 10)
            }
        }
        .background(palette.bgCanvas)
    }

    // MARK: - Incoming Request Approval Bar

    private func incomingRequestBar(_ req: PendingIncomingRequest) -> some View {
        HStack(spacing: 12) {
            Image(systemName: "person.badge.shield.checkmark.fill")
                .font(.title2)
                .foregroundStyle(palette.orange)
            VStack(alignment: .leading, spacing: 2) {
                Text("收到远程连接请求：\(req.viewerName)（\(req.viewerPlatform)）")
                    .font(.system(size: 13.5, weight: .semibold))
                Text(req.sameAccount ? "同账号验证通过" : "已通过协助码验证，请选择授权级别")
                    .font(.system(size: 12))
                    .foregroundStyle(palette.textSecondary)
            }
            Spacer()
            Button("允许控制") {
                hostManager.respondIncomingRequest(accept: true, allowControl: true)
            }
            .buttonStyle(.borderedProminent)
            .controlSize(.small)
            Button("仅观看") {
                hostManager.respondIncomingRequest(accept: true, allowControl: false)
            }
            .buttonStyle(.bordered)
            .controlSize(.small)
            Button("拒绝", role: .destructive) {
                hostManager.respondIncomingRequest(accept: false, allowControl: false)
            }
            .buttonStyle(.bordered)
            .controlSize(.small)
        }
        .padding(12)
        .background(palette.bgCardSolid, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 14, style: .continuous).strokeBorder(palette.orange.opacity(0.45), lineWidth: 1))
        .shadow(color: Color.black.opacity(0.18), radius: 16, y: 6)
    }

    // MARK: - Actions & Lease Flow

    private func connectPartner(viewOnly: Bool) {
        let clean = partnerId.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !clean.isEmpty else { return }
        let code = partnerCode.trimmingCharacters(in: .whitespacesAndNewlines)
        launchRemote(targetId: clean, name: clean, assistCode: code.isEmpty ? nil : code, viewOnly: viewOnly)
    }

    private func launchRemote(
        targetId: String,
        name: String,
        assistCode: String? = nil,
        viewOnly: Bool,
        privacyScreen: Bool? = nil,
        muteHost: Bool? = nil,
        gamepad: Bool? = nil,
        mic: Bool? = nil,
        forceTakeover: Bool = false
    ) {
        let clean = targetId.replacingOccurrences(of: " ", with: "")
        guard !clean.isEmpty else { return }
        if clean == hostManager.localDeviceId || clean == selfDevice?.short_id {
            account.showToast("不能远程控制本机设备")
            return
        }
        if isLocalControlled {
            account.showToast("本机正在被远程控制中，禁止在被控期间操控其他设备")
            return
        }

        let knownDevice = account.devices.first(where: { $0.device_id == clean || $0.short_id == clean })
        if let knownDevice {
            if knownDevice.allow_control == false {
                account.showToast("目标设备已关闭远程控制")
                return
            }
            if knownDevice.host_online == false || (!knownDevice.online && knownDevice.host_online != true)
                || (knownDevice.host_online == nil && qIsMobileOs(knownDevice.os_name)) {
                account.showToast("目标设备远控服务未就绪")
                return
            }
        }
        guard connectingDeviceId == nil else { return }
        connectingDeviceId = clean
        Task {
            let lease = await account.acquireControlSession(targetDeviceId: clean, forceTakeover: forceTakeover)
            await MainActor.run {
                connectingDeviceId = nil
                if let lease, lease.busy == true {
                    account.busyConflict = MacBusyConflictInfo(
                        targetDeviceId: clean,
                        targetDisplayName: name,
                        controlledByName: lease.controlled_by_name ?? "另一台设备",
                        viewOnly: viewOnly
                    )
                    Task { await account.refreshDevices(silent: true) }
                    return
                }

                if knownDevice != nil && lease?.ok != true {
                    account.showToast(lease?.error ?? "控制授权尚未确认")
                    return
                }
                bridge.setAssistCode(assistCode ?? "")
                bridge.setSenderName(account.localDeviceName.isEmpty ? (Host.current().localizedName ?? "Mac") : account.localDeviceName)
                account.recordRecent(deviceId: clean, displayName: name, assistCode: assistCode)

                let effectiveRelay = account.effectiveForcePureRelay
                let launch = RemoteSessionLaunch(
                    targetDeviceId: clean,
                    displayName: name,
                    forceRelay: effectiveRelay,
                    viewOnly: viewOnly,
                    privacyScreen: privacyScreen ?? account.defaultPrivacyScreen,
                    muteHost: muteHost ?? account.muteHostOnControl,
                    gamepad: viewOnly ? false : (gamepad ?? account.gamepadEnabled),
                    mic: viewOnly ? false : (mic ?? account.remoteMicDefault)
                )
                bridge.connect(
                    hubUrl: HubAccountClient.httpToWs(account.hubHttp),
                    targetId: clean,
                    forceRelay: effectiveRelay,
                    relayAssist: false,
                    allowPureRelay: account.hubHealth?.allow_pure_relay ?? account.allowPureRelayFromHub
                )
                onStartRemoteSession(launch)
            }
        }
    }

    private func openTerminal(for dev: AccountDevice, sessionId: String) {
        onOpenTerminalWindow(
            RemoteTerminalLaunch(
                targetDeviceId: dev.device_id,
                displayName: dev.displayLabel,
                sessionId: sessionId,
                forceRelay: account.effectiveForcePureRelay
            )
        )
    }

    private func runQuickLaunch(_ item: MacQuickLaunchItem, on dev: AccountDevice) {
        guard dev.online else {
            account.showToast("目标设备当前离线")
            return
        }
        switch item.kind {
        case "app":
            launchRemote(targetId: dev.device_id, name: dev.displayLabel, viewOnly: false)
            account.showToast("正在连接「\(dev.displayLabel)」以打开 \(item.name)")
        case "privacy":
            launchRemote(targetId: dev.device_id, name: dev.displayLabel, viewOnly: false, privacyScreen: true, muteHost: true)
        case "view_only":
            launchRemote(targetId: dev.device_id, name: dev.displayLabel, viewOnly: true)
        case "gamepad":
            launchRemote(targetId: dev.device_id, name: dev.displayLabel, viewOnly: false, gamepad: true, mic: true)
        case "shell":
            openTerminal(for: dev, sessionId: item.param.isEmpty ? QlinkBridge.defaultPtySessionId : item.param)
        case "files":
            fileTransferDeviceId = dev.device_id
            route = .files(dev.device_id)
        case "forward":
            portForwardDevice = dev
        default:
            launchRemote(targetId: dev.device_id, name: dev.displayLabel, viewOnly: false)
        }
    }

    private func triggerWol(for dev: AccountDevice) {
        guard let mac = dev.mac_address, !mac.isEmpty else {
            editDevice = dev
            account.showToast("请先配置目标设备的网卡 MAC 地址")
            return
        }
        Task {
            do {
                try await bridge.sendWol(mac: mac, broadcastIp: nil)
                await MainActor.run {
                    account.showToast("已发送局域网唤醒 (WoL) 魔术包至 \(mac)")
                    account.pushNotice(title: "已发送远程唤醒", detail: "\(dev.displayLabel) (\(mac))", tone: "ok")
                }
            } catch {
                await MainActor.run {
                    account.showToast("发送 WoL 失败：\(error.localizedDescription)")
                }
            }
        }
    }

    private func nudgeController(_ dev: AccountDevice) {
        guard nudgingDeviceId != dev.device_id else { return }
        nudgingDeviceId = dev.device_id
        Task {
            await account.nudgeDevice(targetDeviceId: dev.device_id, controlledByName: dev.controllerDisplayName)
            try? await Task.sleep(nanoseconds: 3_000_000_000)
            await MainActor.run {
                if nudgingDeviceId == dev.device_id { nudgingDeviceId = nil }
            }
        }
    }

    private func sendQuickHostLock(device: AccountDevice) {
        // If already connected to this target, send directly; otherwise use power API or notify
        if bridge.isConnected {
            bridge.sendHostCommand(action: QLINK_HOST_ACTION_LOCK, enabled: true)
            account.showToast("已锁定远端屏幕")
        } else {
            account.showToast("请在进入桌面会话后使用远程锁屏，或从远程电源下发操作")
        }
    }

    private func sendRemotePower(device: AccountDevice, action: String) {
        let verb = (action == "reboot") ? "重启" : "关机"
        Task {
            do {
                let msg = try await HubAccountClient.powerDevice(
                    hubHttp: account.hubHttp,
                    token: account.token,
                    targetDeviceId: device.device_id,
                    action: action,
                    fromDeviceId: hostManager.localDeviceId
                )
                await MainActor.run {
                    account.showToast(msg)
                    account.pushNotice(title: "已下发远程\(verb)", detail: device.displayLabel, tone: "warn")
                }
            } catch {
                await MainActor.run {
                    account.showToast("远程\(verb)失败：\(error.localizedDescription)")
                }
            }
        }
    }

    private func checkClipboardForInvite() {
        guard let txt = NSPasteboard.general.string(forType: .string),
              let parsed = qParseAssistInvite(txt, selfShortId: selfDevice?.short_id, selfDeviceId: hostManager.localDeviceId),
              parsed.deviceId != dismissedInviteId else { return }
        detectedInvite = (parsed.deviceId, parsed.assistCode)
    }
}
#endif
