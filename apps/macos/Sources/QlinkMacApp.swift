#if os(macOS)
import AppKit
import SwiftUI

#if DEBUG
enum MacUiAuditScene: String {
    case splash
    case login
    case main
    case moreTools = "more_tools"
    case accountSecurity = "account_security"
    case fileTransfer = "file_transfer"
    case terminal
    case portForward = "port_forward"
    case settings
    case remoteCapsule = "remote_capsule"
    case devMonitor = "dev_monitor"

    static func parseFromCommandLine() -> MacUiAuditScene? {
        let args = CommandLine.arguments
        guard let idx = args.firstIndex(of: "--ui-audit"), idx + 1 < args.count else {
            return nil
        }
        return MacUiAuditScene(rawValue: args[idx + 1].trimmingCharacters(in: .whitespacesAndNewlines).lowercased())
    }
}
#endif

@MainActor
final class MacAppCoordinator: ObservableObject {
    let bridge = QlinkBridge()
    let hostManager = MacHostManager()
    let account = MacAccountStore()
    @Published var activeRemoteSession: RemoteSessionLaunch? = nil

    #if DEBUG
    let auditScene: MacUiAuditScene?
    #endif

    init() {
        #if DEBUG
        let parsedAudit = MacUiAuditScene.parseFromCommandLine()
        self.auditScene = parsedAudit
        if let parsedAudit {
            account.bootstrap(bridge: bridge, hostManager: hostManager, skipNetwork: true)
            if parsedAudit != .login && parsedAudit != .splash {
                account.configureForUiAudit(localDeviceId: hostManager.localDeviceId)
            }
            return
        }
        #endif
        account.bootstrap(bridge: bridge, hostManager: hostManager, skipNetwork: false)
    }
}

private struct MacRootView: View {
    @ObservedObject var coordinator: MacAppCoordinator
    @ObservedObject var account: MacAccountStore
    @ObservedObject var hostManager: MacHostManager
    @ObservedObject var bridge: QlinkBridge
    @ObservedObject private var updater = MacAppUpdater.shared
    @Environment(\.openWindow) private var openWindow
    @Environment(\.colorScheme) private var systemColorScheme

    @State private var splashVisible: Bool = true
    @State private var splashProgress: Double = 0.25

    private var resolvedIsDark: Bool {
        switch account.themeMode {
        case .light: return false
        case .dark: return true
        case .system: return systemColorScheme == .dark
        }
    }

    private var preferredScheme: ColorScheme? {
        switch account.themeMode {
        case .light: return .light
        case .dark: return .dark
        case .system: return nil
        }
    }

    var body: some View {
        let palette = QPalette(isDark: resolvedIsDark)

        ZStack {
            #if DEBUG
            if let audit = coordinator.auditScene {
                auditContentView(audit: audit, palette: palette)
            } else {
                normalFlowView(palette: palette)
            }
            #else
            normalFlowView(palette: palette)
            #endif
        }
        .frame(minWidth: 880, idealWidth: 920, minHeight: 640, idealHeight: 680)
        .preferredColorScheme(preferredScheme)
        .onAppear {
            runColdStartSplash()
            updater.checkOnStartupIfNeeded(account: account)
        }
        .sheet(isPresented: $updater.showUpdateSheet) {
            MacUpdateSheetView(updater: updater, account: account, palette: palette)
                .preferredColorScheme(preferredScheme)
        }
    }

    @ViewBuilder
    private func normalFlowView(palette: QPalette) -> some View {
        ZStack {
            if splashVisible && !account.isLoggedIn {
                MacLaunchSplashView(progress: splashProgress, palette: palette)
                    .transition(.opacity)
            } else if account.isLoggedIn {
                ZStack {
                    MacMainView(
                        bridge: bridge,
                        hostManager: hostManager,
                        account: account,
                        palette: palette,
                        onStartRemoteSession: { launch in
                            coordinator.activeRemoteSession = launch
                            openWindow(id: "remote-session", value: launch)
                        },
                        onOpenTerminalWindow: { termLaunch in
                            openWindow(id: "remote-terminal", value: termLaunch)
                        },
                        onOpenDevMonitor: {
                            openWindow(id: "dev-monitor")
                        }
                    )

                    if account.isClientLocked && !account.clientLockPinHash.isEmpty {
                        MacClientLockScreen(account: account, palette: palette)
                            .transition(.opacity)
                    }
                }
            } else {
                MacLoginView(account: account, palette: palette)
            }
        }
        .animation(.easeOut(duration: 0.28), value: splashVisible)
        .animation(.easeOut(duration: 0.2), value: account.isClientLocked)
    }

    #if DEBUG
    @ViewBuilder
    private func auditContentView(audit: MacUiAuditScene, palette: QPalette) -> some View {
        let firstRemote = account.devices.first(where: { $0.isDesktop && $0.device_id != hostManager.localDeviceId })
        switch audit {
        case .splash:
            MacLaunchSplashView(progress: 0.68, palette: palette)
        case .login:
            MacLoginView(account: account, palette: palette)
        case .terminal:
            MacTerminalView(
                bridge: bridge,
                hubWsUrl: HubAccountClient.httpToWs(account.hubHttp),
                targetDeviceId: firstRemote?.device_id ?? "QL-AUDIT-TERM",
                targetDisplayName: firstRemote?.displayLabel ?? "工作室主力 Win PC",
                sessionId: QlinkBridge.defaultPtySessionId,
                forceRelay: false
            )
        case .devMonitor:
            MacDevMonitorView(bridge: bridge, hostManager: hostManager, account: account, palette: palette)
        case .remoteCapsule:
            MacRemoteWindowView(
                bridge: bridge,
                account: account,
                targetDeviceId: firstRemote?.device_id ?? "QL-AUDIT-WIN",
                targetDisplayName: firstRemote?.displayLabel ?? "工作室主力 Win PC",
                forceRelay: false,
                initialViewOnly: false,
                onDisconnect: {}
            )
        default:
            let overrideRoute: MacMainRoute? = {
                switch audit {
                case .accountSecurity: return .accountSecurity
                case .fileTransfer: return .files(firstRemote?.device_id)
                case .settings: return .settings
                case .main, .moreTools, .portForward:
                    return firstRemote.map { .device($0.device_id) } ?? .all
                default: return nil
                }
            }()
            let auditModal: MacAuditModalKind = {
                switch audit {
                case .moreTools: return .moreTools
                case .portForward: return .portForward
                default: return .none
                }
            }()
            MacMainView(
                bridge: bridge,
                hostManager: hostManager,
                account: account,
                palette: palette,
                initialRouteOverride: overrideRoute,
                initialAuditModal: auditModal,
                onStartRemoteSession: { launch in
                    coordinator.activeRemoteSession = launch
                    openWindow(id: "remote-session", value: launch)
                },
                onOpenTerminalWindow: { termLaunch in
                    openWindow(id: "remote-terminal", value: termLaunch)
                },
                onOpenDevMonitor: {
                    openWindow(id: "dev-monitor")
                }
            )
        }
    }
    #endif

    private func runColdStartSplash() {
        #if DEBUG
        if coordinator.auditScene != nil {
            splashVisible = false
            return
        }
        #endif
        if account.isLoggedIn {
            // Cached session already valid: skip login/splash wait so cold start opens main UI directly.
            splashProgress = 1.0
            splashVisible = false
            return
        }
        splashProgress = 0.45
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.16) {
            splashProgress = 0.90
        }
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.36) {
            splashProgress = 1.0
            withAnimation(.easeOut(duration: 0.2)) {
                splashVisible = false
            }
        }
    }
}

private struct MacMenuBarContent: View {
    @ObservedObject var hostManager: MacHostManager
    @ObservedObject var account: MacAccountStore
    @ObservedObject var bridge: QlinkBridge
    @Environment(\.openWindow) private var openWindow

    var body: some View {
        Text("设备码：\(hostManager.localDeviceId)")
        Text("被控状态：\(hostManager.hostStateText)")
        Divider()
        Button("复制本机设备码") {
            NSPasteboard.general.clearContents()
            NSPasteboard.general.setString(hostManager.localDeviceId, forType: .string)
        }
        Button(hostManager.isHosting ? "停止被控端" : "开启本机被控端") {
            if hostManager.isHosting {
                hostManager.stopHosting()
            } else {
                hostManager.startHosting(hubHttp: account.hubHttp, deviceName: account.localDeviceName)
            }
        }
        if account.isLoggedIn && !account.clientLockPinHash.isEmpty {
            Button(account.isClientLocked ? "主窗口已锁定" : "锁定客户端界面") {
                account.lockClientNow()
                NSApp.activate(ignoringOtherApps: true)
                openWindow(id: "main")
            }
            .disabled(account.isClientLocked)
        }
        #if QLINK_DEV_CHANNEL
        Button("打开开发者监测台") {
            NSApp.activate(ignoringOtherApps: true)
            openWindow(id: "dev-monitor")
        }
        #endif
        Divider()
        Button("打开主窗口") {
            NSApp.activate(ignoringOtherApps: true)
            openWindow(id: "main")
        }
        Button("退出 Qlink") {
            let activeTarget = account.activeControlTargetId
            hostManager.stopHosting()
            bridge.disconnectAll()
            if let activeTarget {
                Task {
                    await account.releaseControlSession(targetDeviceId: activeTarget)
                    await MainActor.run { NSApp.terminate(nil) }
                }
            } else {
                NSApp.terminate(nil)
            }
        }
    }
}

@main
struct QlinkMacApp: App {
    @StateObject private var coordinator = MacAppCoordinator()
    @Environment(\.openWindow) private var openWindow

    var body: some Scene {
        WindowGroup("Qlink", id: "main") {
            MacRootView(
                coordinator: coordinator,
                account: coordinator.account,
                hostManager: coordinator.hostManager,
                bridge: coordinator.bridge
            )
        }
        .windowStyle(.hiddenTitleBar)
        .defaultSize(width: 920, height: 680)
        .commands {
            CommandGroup(replacing: .appSettings) {
                Button("偏好设置...") {
                    NSApp.activate(ignoringOtherApps: true)
                    NotificationCenter.default.post(name: .qlinkOpenSettings, object: nil)
                }
                .keyboardShortcut(",", modifiers: .command)
            }
            CommandGroup(after: .windowList) {
                Button("切换服务节点 (登录页)") {
                    NotificationCenter.default.post(name: .qlinkToggleServerModal, object: nil)
                }
                .keyboardShortcut("s", modifiers: [.command, .shift])

                #if QLINK_DEV_CHANNEL
                Button("开发者实时监测台") {
                    openWindow(id: "dev-monitor")
                }
                .keyboardShortcut("d", modifiers: [.command, .shift])
                #endif
            }
        }

        WindowGroup("Qlink 远程桌面", id: "remote-session", for: RemoteSessionLaunch.self) { $launch in
            if let launch {
                MacRemoteWindowView(
                    bridge: coordinator.bridge,
                    account: coordinator.account,
                    targetDeviceId: launch.targetDeviceId,
                    targetDisplayName: launch.displayName,
                    forceRelay: launch.forceRelay,
                    initialViewOnly: launch.viewOnly,
                    initialPrivacyScreen: launch.privacyScreen,
                    initialMuteHost: launch.muteHost,
                    initialGamepad: launch.gamepad,
                    initialMic: launch.mic,
                    onDisconnect: {
                        coordinator.activeRemoteSession = nil
                        Task {
                            await coordinator.account.releaseControlSession(targetDeviceId: launch.targetDeviceId)
                        }
                    }
                )
            } else {
                Text("当前无活动的远控会话")
                    .frame(width: 480, height: 320)
            }
        }
        .defaultSize(width: 1280, height: 800)

        WindowGroup("Qlink 远程终端", id: "remote-terminal", for: RemoteTerminalLaunch.self) { $termLaunch in
            if let termLaunch {
                MacTerminalView(
                    bridge: coordinator.bridge,
                    hubWsUrl: HubAccountClient.httpToWs(coordinator.account.hubHttp),
                    targetDeviceId: termLaunch.targetDeviceId,
                    targetDisplayName: termLaunch.displayName,
                    sessionId: termLaunch.sessionId,
                    forceRelay: termLaunch.forceRelay
                )
            } else {
                Text("未指定远程终端目标设备")
                    .frame(width: 480, height: 320)
            }
        }
        .defaultSize(width: 860, height: 560)

        WindowGroup("Qlink 开发者监测台", id: "dev-monitor") {
            let palette = QPalette(isDark: coordinator.account.themeMode == .dark)
            MacDevMonitorView(
                bridge: coordinator.bridge,
                hostManager: coordinator.hostManager,
                account: coordinator.account,
                palette: palette
            )
        }
        .defaultSize(width: 900, height: 600)

        MenuBarExtra {
            MacMenuBarContent(
                hostManager: coordinator.hostManager,
                account: coordinator.account,
                bridge: coordinator.bridge
            )
        } label: {
            Image(systemName: coordinator.hostManager.isHosting ? "antenna.radiowaves.left.and.right" : "display")
        }
    }
}
#endif
