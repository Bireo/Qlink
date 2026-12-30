import CoreImage
import Darwin
import QlinkCore
import SwiftUI
import UIKit

/// Collects real iOS/iPadOS hardware specifications for Hub device registration, heartbeat, and local fallback display.
private enum IOSDeviceHardwareCollector {
    static func machineIdentifier() -> String {
        var sys = utsname()
        uname(&sys)
        let mirror = Mirror(reflecting: sys.machine)
        let raw = mirror.children.reduce(into: "") { acc, el in
            guard let v = el.value as? Int8, v != 0 else { return }
            acc.append(Character(UnicodeScalar(UInt8(bitPattern: v))))
        }
        return raw.isEmpty ? UIDevice.current.model : raw
    }

    static func modelAndChip(for id: String) -> (model: String, chip: String) {
        switch id {
        // iPhone 17 / Air family
        case "iPhone18,1": return ("iPhone 17 Pro", "Apple A19 Pro")
        case "iPhone18,2": return ("iPhone 17 Pro Max", "Apple A19 Pro")
        case "iPhone18,3": return ("iPhone 17", "Apple A19")
        case "iPhone18,4": return ("iPhone Air", "Apple A19 Pro")
        // iPhone 16 family
        case "iPhone17,1": return ("iPhone 16 Pro", "Apple A18 Pro")
        case "iPhone17,2": return ("iPhone 16 Pro Max", "Apple A18 Pro")
        case "iPhone17,3": return ("iPhone 16", "Apple A18")
        case "iPhone17,4": return ("iPhone 16 Plus", "Apple A18")
        case "iPhone17,5": return ("iPhone 16e", "Apple A18")
        // iPhone 15 family
        case "iPhone16,1": return ("iPhone 15 Pro", "Apple A17 Pro")
        case "iPhone16,2": return ("iPhone 15 Pro Max", "Apple A17 Pro")
        case "iPhone15,4": return ("iPhone 15", "Apple A16 Bionic")
        case "iPhone15,5": return ("iPhone 15 Plus", "Apple A16 Bionic")
        // iPhone 14 family
        case "iPhone15,2": return ("iPhone 14 Pro", "Apple A16 Bionic")
        case "iPhone15,3": return ("iPhone 14 Pro Max", "Apple A16 Bionic")
        case "iPhone14,7": return ("iPhone 14", "Apple A15 Bionic")
        case "iPhone14,8": return ("iPhone 14 Plus", "Apple A15 Bionic")
        // iPhone 13 / SE 3 family
        case "iPhone14,2": return ("iPhone 13 Pro", "Apple A15 Bionic")
        case "iPhone14,3": return ("iPhone 13 Pro Max", "Apple A15 Bionic")
        case "iPhone14,4": return ("iPhone 13 mini", "Apple A15 Bionic")
        case "iPhone14,5": return ("iPhone 13", "Apple A15 Bionic")
        case "iPhone14,6": return ("iPhone SE (3rd gen)", "Apple A15 Bionic")
        // iPhone 12 family
        case "iPhone13,1": return ("iPhone 12 mini", "Apple A14 Bionic")
        case "iPhone13,2": return ("iPhone 12", "Apple A14 Bionic")
        case "iPhone13,3": return ("iPhone 12 Pro", "Apple A14 Bionic")
        case "iPhone13,4": return ("iPhone 12 Pro Max", "Apple A14 Bionic")
        // iPhone 11 family
        case "iPhone12,1": return ("iPhone 11", "Apple A13 Bionic")
        case "iPhone12,3": return ("iPhone 11 Pro", "Apple A13 Bionic")
        case "iPhone12,5": return ("iPhone 11 Pro Max", "Apple A13 Bionic")
        // iPad Pro / Air / mini
        case "iPad16,3", "iPad16,4": return ("iPad Pro 11\" (M4)", "Apple M4")
        case "iPad16,5", "iPad16,6": return ("iPad Pro 13\" (M4)", "Apple M4")
        case "iPad16,1", "iPad16,2": return ("iPad mini (A17 Pro)", "Apple A17 Pro")
        case "iPad14,8", "iPad14,9": return ("iPad Air 11\" (M2)", "Apple M2")
        case "iPad14,10", "iPad14,11": return ("iPad Air 13\" (M2)", "Apple M2")
        case "iPad14,3", "iPad14,4": return ("iPad Pro 11\" (M2)", "Apple M2")
        case "iPad14,5", "iPad14,6": return ("iPad Pro 12.9\" (M2)", "Apple M2")
        case "iPad13,16", "iPad13,17": return ("iPad Air (M1)", "Apple M1")
        case "iPad13,18", "iPad13,19": return ("iPad (10th gen)", "Apple A14 Bionic")
        case "iPad13,4", "iPad13,5", "iPad13,6", "iPad13,7": return ("iPad Pro 11\" (M1)", "Apple M1")
        case "iPad13,8", "iPad13,9", "iPad13,10", "iPad13,11": return ("iPad Pro 12.9\" (M1)", "Apple M1")
        case "iPad13,1", "iPad13,2": return ("iPad Air (4th gen)", "Apple A14 Bionic")
        case "iPad14,1", "iPad14,2": return ("iPad mini (6th gen)", "Apple A15 Bionic")
        case "iPad8,9", "iPad8,10": return ("iPad Pro 11\" (2020)", "Apple A12Z Bionic")
        case "iPad8,11", "iPad8,12": return ("iPad Pro 12.9\" (2020)", "Apple A12Z Bionic")
        case "iPad8,1", "iPad8,2", "iPad8,3", "iPad8,4": return ("iPad Pro 11\" (2018)", "Apple A12X Bionic")
        case "iPad8,5", "iPad8,6", "iPad8,7", "iPad8,8": return ("iPad Pro 12.9\" (2018)", "Apple A12X Bionic")
        default:
            if id.hasPrefix("iPad") { return (id, "Apple Silicon") }
            if id.hasPrefix("iPhone") { return (id, "Apple A-Series") }
            return (UIDevice.current.model, id)
        }
    }

    static func lanIpAddress() -> String? {
        var ifaddr: UnsafeMutablePointer<ifaddrs>?
        guard getifaddrs(&ifaddr) == 0, let first = ifaddr else { return nil }
        defer { freeifaddrs(ifaddr) }
        var fallbackEn: String?
        var cursor: UnsafeMutablePointer<ifaddrs>? = first
        while let ptr = cursor {
            let iface = ptr.pointee
            let flags = Int32(iface.ifa_flags)
            let isUp = (flags & IFF_UP) != 0
            let isLoopback = (flags & IFF_LOOPBACK) != 0
            if isUp && !isLoopback, let addr = iface.ifa_addr, addr.pointee.sa_family == UInt8(AF_INET) {
                let name = String(cString: iface.ifa_name)
                var host = [CChar](repeating: 0, count: Int(NI_MAXHOST))
                if getnameinfo(addr, socklen_t(addr.pointee.sa_len), &host, socklen_t(host.count), nil, 0, NI_NUMERICHOST) == 0 {
                    let ip = String(cString: host)
                    if !ip.isEmpty && !ip.hasPrefix("169.254.") {
                        if name == "en0" { return ip }
                        if name.hasPrefix("en") && fallbackEn == nil { fallbackEn = ip }
                    }
                }
            }
            cursor = iface.ifa_next
        }
        return fallbackEn
    }

    @MainActor
    private static let cachedStaticMeta: (model: String, chip: String, ramGb: Int, osVer: String) = {
        let machine = machineIdentifier()
        let (model, chip) = modelAndChip(for: machine)
        let ramGb = max(1, Int(round(Double(ProcessInfo.processInfo.physicalMemory) / 1_073_741_824.0)))
        let osVer = "\(UIDevice.current.systemName) \(UIDevice.current.systemVersion)"
        return (model, chip, ramGb, osVer)
    }()

    @MainActor
    static func collectHardware() -> DeviceHardware {
        let meta = cachedStaticMeta
        let nb = UIScreen.main.nativeBounds
        let w = Int(round(nb.width))
        let h = Int(round(nb.height))
        let hz = max(60, UIScreen.main.maximumFramesPerSecond)
        let screen = "\(w)×\(h) · \(hz)Hz"
        return DeviceHardware(
            cpu: meta.chip,
            gpu: meta.model,
            ram_gb: meta.ramGb,
            os_version: meta.osVer,
            screen: screen,
            lan_ip: lanIpAddress()
        )
    }

    @MainActor
    static func collectPayload() -> [String: Any] {
        let hw = collectHardware()
        var dict: [String: Any] = [:]
        if let cpu = hw.cpu, !cpu.isEmpty { dict["cpu"] = cpu }
        if let gpu = hw.gpu, !gpu.isEmpty { dict["gpu"] = gpu }
        if let ram = hw.ram_gb, ram > 0 { dict["ram_gb"] = ram }
        if let os = hw.os_version, !os.isEmpty { dict["os_version"] = os }
        if let screen = hw.screen, !screen.isEmpty { dict["screen"] = screen }
        if let ip = hw.lan_ip, !ip.isEmpty { dict["lan_ip"] = ip }
        return dict
    }
}

private let qBgCanvas = Color(red: 0.961, green: 0.961, blue: 0.969)
private let qBrandBlue = Color(red: 0.0, green: 0.478, blue: 1.0)
private let qBrandBlueSoft = Color(red: 0.91, green: 0.949, blue: 1.0)
private let qOnlineGreen = Color(red: 0.188, green: 0.82, blue: 0.345)
private let qTextPrimary = Color(red: 0.114, green: 0.114, blue: 0.122)
private let qTextSecondary = Color(red: 0.431, green: 0.431, blue: 0.451)

private final class RefreshFlightFlag {
    var inFlight = false
}

/// Qlink iOS application with Apple iOS 26 Native Liquid Glass & full modular remote suite.
struct RemoteDesktopView: View {
    @Environment(\.scenePhase) private var scenePhase
    @StateObject private var bridge = QlinkBridge()
    @StateObject private var remoteStore = RemoteSessionStore()
    @StateObject private var updateManager = AppUpdateManager()
    @StateObject private var permissionsManager = SystemPermissionsManager()

    @State private var detailFileTarget: AccountDevice? = nil
    @State private var detailTerminalTarget: AccountDevice? = nil
    @State private var detailMoreToolsTarget: AccountDevice? = nil

    @AppStorage("qlink_v2_hub_http") private var hubHttp = HubAccountClient.defaultHubHttp
    @AppStorage("qlink_v2_auth_token") private var authToken = ""
    @AppStorage("qlink_v2_user_name") private var savedUsername = ""
    @AppStorage("qlink_v2_display_name") private var savedDisplayName = ""
    @AppStorage("qlink_v2_bio") private var savedBio = ""
    @AppStorage("qlink_v2_avatar") private var savedAvatar = ""
    @AppStorage("qlink_v2_force_relay") private var forceRelay = false
    @AppStorage("qlink_v2_default_muted") private var defaultMuted = false
    @AppStorage("qlink_v2_keep_awake") private var keepScreenAwake = true
    @AppStorage("qlink.hud.show") private var showHud = true
    @AppStorage("qlink.mouse.btns") private var showMouseButtons = true
    @AppStorage("qlink_v2_auto_check_update") private var autoCheckUpdate = true

    @State private var currentUser: AccountUser?
    @State private var devices: [AccountDevice] = RemoteDesktopView.loadCachedDevicesIfAuthenticated()
    @State private var hasLoadedOnce = !RemoteDesktopView.loadCachedDevicesIfAuthenticated().isEmpty
    @State private var refreshing = false
    @State private var showLaunchSplash = true
    @State private var launchSplashOpacity: Double = 1.0
    private let refreshFlight = RefreshFlightFlag()
    @State private var toastMsg: String?

    @State private var activeTab = 0 // 0=设备 1=协助 2=文件 3=我的
    @State private var profileSubPageActive = false
    @State private var coldStartResumeSession: IOSLastActiveSession? = RemoteSessionStore.loadLastActiveSession(maxAgeSec: 15 * 60)
    @State private var selectedDevice: AccountDevice?
    @State private var showQrScanner = false
    @State private var pendingQrAuth: QrScanInfo?

    // Active remote desktop session state
    @State private var activeTargetId: String?
    @State private var activeTargetName = ""
    @State private var activeTargetOsName = ""
    @State private var activeViewOnly = false
    @State private var audioMuted = false
    @State private var allowPureRelay = false
    @State private var allowCfRelay = false
    /// Per-session only relay optimization (always defaults to false = Direct/P2P, auto-resets on exit!)
    @State private var sessionRelayBoost = false
    @State private var controlLeaseTask: Task<Void, Never>? = nil
    @State private var devicePollTask: Task<Void, Never>? = nil
    @State private var nudgingDeviceId: String? = nil
    @State private var pendingTakeoverDevice: AccountDevice? = nil
    @State private var pendingPowerDevice: AccountDevice? = nil
    @State private var pendingPowerAction: String = "shutdown"
    @State private var pendingLaunchAppTarget: String? = nil
    @State private var boundSessionKey: String = ""
    @State private var recentlyRemovedDeviceIds: [String: Date] = [:]

    var body: some View {
        ZStack {
            qBgCanvas.ignoresSafeArea()

            if let targetId = activeTargetId {
                IOSRemoteWorkspaceShell(
                    bridge: bridge,
                    videoController: bridge.videoController,
                    hubWsUrl: HubAccountClient.httpToWs(hubHttp),
                    targetId: targetId,
                    targetName: activeTargetName,
                    targetOsName: activeTargetOsName,
                    store: remoteStore,
                    onToggleAudioOutput: { enabled in
                        audioMuted = !enabled
                        bridge.audioOutputMuted = !enabled
                    },
                    onToggleRelayReconnect: { useRelayAssist in
                        startRemoteSession(
                            targetId: targetId,
                            title: activeTargetName,
                            viewOnly: remoteStore.viewOnly,
                            muteOverride: !remoteStore.soundEnabled,
                            forceRelayOverride: nil,
                            relayAssistOverride: useRelayAssist,
                            preserveAssistCode: true,
                            isAssist: remoteStore.isAssistSession
                        )
                    },
                    onForceRelayReconnect: {
                        startRemoteSession(
                            targetId: targetId,
                            title: activeTargetName,
                            viewOnly: remoteStore.viewOnly,
                            muteOverride: !remoteStore.soundEnabled,
                            forceRelayOverride: true,
                            relayAssistOverride: false,
                            preserveAssistCode: true,
                            isAssist: remoteStore.isAssistSession
                        )
                    },
                    onExit: { exitRemoteSession() }
                )
                .onChange(of: bridge.authRejectedMessage) { msg in
                    guard let msg, !msg.isEmpty else { return }
                    if msg.contains("控制中") || msg.contains("接管") || msg.contains("主动断开") || msg.contains("本机") {
                        showToast(msg)
                        exitRemoteSession()
                    }
                }
                .transition(.opacity)
                .zIndex(20)
            } else if authToken.isEmpty {
                IOSLoginView(
                    hubHttp: $hubHttp,
                    onLoggedIn: { token, user in
                        withAnimation(.spring(response: 0.38, dampingFraction: 0.86)) {
                            authToken = token
                            currentUser = user
                            savedUsername = user.username
                            savedDisplayName = user.display_name
                            savedBio = user.bio ?? ""
                            savedAvatar = user.avatar ?? ""
                        }
                        Task { await refreshDevices(silent: false) }
                    },
                    onToast: showToast
                )
                .transition(.opacity.combined(with: .scale(scale: 0.97)))
            } else {
                // Keep home TabShell mounted underneath pushed views so left-edge swipe back
                // reveals the real home screen without 120Hz root state mutations.
                let hasOverlay = showQrScanner || pendingQrAuth != nil || selectedDevice != nil
                let scrimAlpha: Double = hasOverlay ? 0.12 : 0

                ZStack {
                    Group {
                        #if compiler(>=6.2)
                        if #available(iOS 26.0, *) {
                            nativeLiquidGlassTabShell
                        } else {
                            legacyTabShell
                        }
                        #else
                        legacyTabShell
                        #endif
                    }
                    .allowsHitTesting(!hasOverlay)

                    if hasOverlay {
                        Color.black.opacity(scrimAlpha)
                            .ignoresSafeArea()
                            .allowsHitTesting(false)
                    }

                    if let dev = selectedDevice {
                        IOSDeviceDetailView(
                            device: dev,
                            isSelf: dev.device_id == bridge.localDeviceId,
                            localDeviceId: bridge.localDeviceId,
                            isNudging: nudgingDeviceId == dev.device_id,
                            onNudge: { nudgeDevice(dev) },
                            onTakeover: { pendingTakeoverDevice = dev },
                            onBack: {
                                withAnimation(.spring(response: 0.34, dampingFraction: 0.86)) {
                                    selectedDevice = nil
                                }
                            },
                            onEnterDesktop: { viewOnly, muteOverride, relayOverride, launchAppTarget in
                                startRemoteSession(
                                    targetId: dev.device_id,
                                    title: dev.displayLabel,
                                    viewOnly: viewOnly,
                                    muteOverride: muteOverride,
                                    forceRelayOverride: relayOverride,
                                    launchAppTarget: launchAppTarget,
                                    isAssist: false
                                )
                            },
                            onToggleFavorite: {
                                Task {
                                    let nextFav = !(dev.is_favorite ?? false)
                                    do {
                                        try await HubAccountClient.updateDevice(hubHttp: hubHttp, token: authToken, deviceId: dev.device_id, isFavorite: nextFav)
                                        showToast(nextFav ? "已收藏" : "已取消收藏")
                                        await refreshDevices(silent: true)
                                    } catch {
                                        showToast(error.localizedDescription)
                                    }
                                }
                            },
                            onRename: { newAlias in
                                Task {
                                    do {
                                        try await HubAccountClient.updateDevice(hubHttp: hubHttp, token: authToken, deviceId: dev.device_id, alias: newAlias)
                                        showToast("备注已更新")
                                        await refreshDevices(silent: true)
                                    } catch {
                                        showToast(error.localizedDescription)
                                    }
                                }
                            },
                            onRemove: { @MainActor in
                                await removeAccountDevice(dev)
                            },
                            onToast: { msg in
                                switch msg {
                                case "ACTION_FILES":
                                    withAnimation(.spring(response: 0.30, dampingFraction: 0.88)) { detailFileTarget = dev }
                                case "ACTION_TERMINAL":
                                    openAccountTerminal(dev)
                                case "ACTION_MORE_TOOLS":
                                    withAnimation(.spring(response: 0.30, dampingFraction: 0.88)) { detailMoreToolsTarget = dev }
                                default: showToast(msg)
                                }
                            }
                        )
                        .background(qBgCanvas.ignoresSafeArea())
                        .edgeSwipeBack(
                            enabled: detailFileTarget == nil && detailTerminalTarget == nil && detailMoreToolsTarget == nil && pendingQrAuth == nil && !showQrScanner
                        ) {
                            selectedDevice = nil
                        }
                        .alert(
                            "确认强制接管",
                            isPresented: Binding(
                                get: { pendingTakeoverDevice != nil },
                                set: { if !$0 { pendingTakeoverDevice = nil } }
                            ),
                            presenting: pendingTakeoverDevice
                        ) { tDev in
                            Button("取消", role: .cancel) { pendingTakeoverDevice = nil }
                            Button("确认接管", role: .destructive) {
                                pendingTakeoverDevice = nil
                                startRemoteSession(
                                    targetId: tDev.device_id,
                                    title: tDev.displayLabel,
                                    viewOnly: false,
                                    forceTakeover: true,
                                    isAssist: false
                                )
                            }
                        } message: { tDev in
                            Text("「\(tDev.controllerDisplayName)」正在控制「\(tDev.displayLabel)」，确定强制接管并断开对方连接吗？")
                        }
                        .alert(
                            pendingPowerAction == "reboot" ? "确认远程重启" : "确认远程关机",
                            isPresented: Binding(
                                get: { pendingPowerDevice != nil },
                                set: { if !$0 { pendingPowerDevice = nil } }
                            ),
                            presenting: pendingPowerDevice
                        ) { pDev in
                            Button("取消", role: .cancel) { pendingPowerDevice = nil }
                            Button(pendingPowerAction == "reboot" ? "确认重启" : "确认关机", role: .destructive) {
                                let act = pendingPowerAction
                                pendingPowerDevice = nil
                                executeOutsideRemotePower(device: pDev, action: act)
                            }
                        } message: { pDev in
                            Text("确定要远程\(pendingPowerAction == "reboot" ? "重启" : "关机")「\(pDev.displayLabel)」吗？请确认远端重要文件已保存。")
                        }
                        .transition(.move(edge: .trailing))
                        .zIndex(2)
                    }

                    // Horizontal push-stack overlays for Device Detail tools (replaces .fullScreenCover so
                    // right-swipe back slides horizontally with zero conflicting top-to-bottom UIKit drop).
                    if let ftDev = detailFileTarget {
                        IOSLightFileTransferSheet(
                            deviceName: ftDev.displayLabel,
                            hubWsUrl: HubAccountClient.httpToWs(hubHttp),
                            targetId: ftDev.device_id,
                            forceRelay: allowPureRelay ? forceRelay : false,
                            bridge: bridge,
                            onDismiss: {
                                withAnimation(.spring(response: 0.30, dampingFraction: 0.88)) {
                                    detailFileTarget = nil
                                }
                            }
                        )
                        .edgeSwipeBack { detailFileTarget = nil }
                        .transition(.move(edge: .trailing))
                        .zIndex(2.5)
                    }

                    if let tDev = detailTerminalTarget {
                        IOSRemoteTerminalSheet(
                            hubWsUrl: HubAccountClient.httpToWs(hubHttp),
                            targetId: tDev.device_id,
                            forceRelay: allowPureRelay ? forceRelay : false,
                            bridge: bridge,
                            onDismiss: {
                                withAnimation(.spring(response: 0.30, dampingFraction: 0.88)) {
                                    detailTerminalTarget = nil
                                }
                            }
                        )
                        .edgeSwipeBack {
                            // The sheet cancels only its own PTY owner/ticket on disappearance.
                            detailTerminalTarget = nil
                        }
                        .transition(.move(edge: .trailing))
                        .zIndex(2.6)
                    }

                    if let mDev = detailMoreToolsTarget {
                        IOSLightMoreToolsSheet(
                            online: mDev.online,
                            remoteControlAvailable: mDev.remoteControlAvailable && mDev.device_id != bridge.localDeviceId,
                            toolOrder: $remoteStore.toolOrder,
                            onAction: { key in
                                withAnimation(.spring(response: 0.30, dampingFraction: 0.88)) {
                                    detailMoreToolsTarget = nil
                                }
                                switch key {
                                case "files":
                                    withAnimation(.spring(response: 0.30, dampingFraction: 0.88)) { detailFileTarget = mDev }
                                case "viewOnly":
                                    if let reason = mDev.remoteControlBlockReason { showToast(reason) }
                                    else { startRemoteSession(targetId: mDev.device_id, title: mDev.displayLabel, viewOnly: true, isAssist: false) }
                                case "terminal":
                                    openAccountTerminal(mDev)
                                case "wol":
                                    let mac = (mDev.mac_address ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
                                    if mac.isEmpty {
                                        showToast("该设备未上报 MAC 地址，请先在电脑端上线一次以自动同步")
                                    } else {
                                        permissionsManager.probeLocalNetworkIfNeeded()
                                        showToast("正在发送 WoL 唤醒包...")
                                        Task {
                                            do {
                                                try await QlinkBridge.sendWol(mac: mac)
                                                showToast("已向 \(mDev.displayLabel) 发送 WoL 魔术包")
                                            } catch {
                                                showToast("唤醒失败：\(error.localizedDescription)")
                                            }
                                        }
                                    }
                                case "reboot":
                                    if let reason = mDev.remoteControlBlockReason {
                                        showToast(reason)
                                    } else if mDev.device_id != bridge.localDeviceId {
                                        pendingPowerAction = "reboot"
                                        pendingPowerDevice = mDev
                                    }
                                case "shutdown":
                                    if let reason = mDev.remoteControlBlockReason {
                                        showToast(reason)
                                    } else if mDev.device_id != bridge.localDeviceId {
                                        pendingPowerAction = "shutdown"
                                        pendingPowerDevice = mDev
                                    }
                                default: break
                                }
                            },
                            onDismiss: {
                                remoteStore.persist()
                                withAnimation(.spring(response: 0.30, dampingFraction: 0.88)) {
                                    detailMoreToolsTarget = nil
                                }
                            }
                        )
                        .edgeSwipeBack {
                            remoteStore.persist()
                            detailMoreToolsTarget = nil
                        }
                        .transition(.move(edge: .trailing))
                        .zIndex(2.7)
                    }

                    if let qr = pendingQrAuth {
                        IOSQrAuthConfirmView(
                            info: qr,
                            onConfirm: {
                                Task {
                                    do {
                                        try await HubAccountClient.qrConfirm(hubHttp: hubHttp, token: authToken, qrId: qr.qr_id)
                                        withAnimation(.spring(response: 0.32, dampingFraction: 0.86)) {
                                            pendingQrAuth = nil
                                        }
                                        showToast("已授权登录")
                                        try? await Task.sleep(nanoseconds: 1_200_000_000)
                                        await refreshDevices(silent: false)
                                    } catch {
                                        showToast(error.localizedDescription)
                                    }
                                }
                            },
                            onCancel: {
                                let qid = qr.qr_id
                                withAnimation(.spring(response: 0.32, dampingFraction: 0.86)) {
                                    pendingQrAuth = nil
                                }
                                Task { await HubAccountClient.qrCancel(hubHttp: hubHttp, token: authToken, qrId: qid) }
                            }
                        )
                        .background(qBgCanvas.ignoresSafeArea())
                        .edgeSwipeBack {
                            let qid = qr.qr_id
                            pendingQrAuth = nil
                            Task { await HubAccountClient.qrCancel(hubHttp: hubHttp, token: authToken, qrId: qid) }
                        }
                        .transition(.move(edge: .trailing))
                        .zIndex(3)
                    }

                    if showQrScanner {
                        QRScannerView(
                            onVerify: { raw in
                                await verifyQrDetected(raw)
                            },
                            onClose: {
                                withAnimation(.spring(response: 0.32, dampingFraction: 0.86)) {
                                    showQrScanner = false
                                }
                            }
                        )
                        .edgeSwipeBack {
                            showQrScanner = false
                        }
                        .transition(.move(edge: .trailing))
                        .zIndex(4)
                    }
                }
                .transition(.identity)
                .zIndex(0)
            }

            #if QLINK_DEV_CHANNEL
            DevMonitorOverlay(
                hubHttp: hubHttp,
                token: authToken,
                deviceId: bridge.localDeviceId,
                bridge: bridge,
                onToast: showToast
            )
            #endif

            // Compact Bottom Floating Toast Pill (2s auto-dismiss, never covers Dynamic Island / HUD)
            if let toastMsg {
                VStack {
                    Spacer()
                    if activeTargetId != nil {
                        Text(toastMsg)
                            .font(.system(size: 11.5, weight: .medium))
                            .foregroundStyle(.white)
                            .padding(.horizontal, 12)
                            .padding(.vertical, 6)
                            .background(Color(red: 0.11, green: 0.12, blue: 0.15).opacity(0.90), in: Capsule())
                            .overlay(Capsule().stroke(Color.white.opacity(0.14), lineWidth: 0.5))
                            .padding(.bottom, 24)
                    } else {
                        Text(toastMsg)
                            .font(.system(size: 12.5, weight: .medium))
                            .foregroundStyle(.white)
                            .padding(.horizontal, 15)
                            .padding(.vertical, 8)
                            .darkLiquidGlass(in: Capsule(), interactive: false)
                            .padding(.bottom, 88)
                    }
                }
                .allowsHitTesting(false)
                .transition(.move(edge: .bottom).combined(with: .opacity))
            }

            // Pixel-matched native launch handoff overlay: zero artificial sleep,
            // dismisses as soon as QlinkBridge core init finishes (with a 450ms hard ceiling).
            if showLaunchSplash {
                QlinkLaunchSplashOverlay()
                    .opacity(launchSplashOpacity)
                    .allowsHitTesting(launchSplashOpacity > 0.5)
                    .zIndex(999)
            }
        }
        .applyRoundedFont()
        .preferredColorScheme((activeTargetId != nil && !remoteStore.showFileTransferModal) ? .dark : .light)
        .onChange(of: activeTargetId != nil && !remoteStore.showFileTransferModal) { darkStyle in
            Self.applyWindowInterfaceStyle(dark: darkStyle)
        }
        .animation(.spring(response: 0.36, dampingFraction: 0.86), value: activeTargetId)
        .animation(.spring(response: 0.36, dampingFraction: 0.86), value: authToken.isEmpty)
        .animation(.spring(response: 0.34, dampingFraction: 0.86), value: selectedDevice?.id)
        .animation(.spring(response: 0.34, dampingFraction: 0.86), value: pendingQrAuth?.id)
        .onChange(of: keepScreenAwake) { val in
            UIApplication.shared.isIdleTimerDisabled = val && activeTargetId != nil
        }
        .onAppear {
            Self.applyWindowInterfaceStyle(dark: activeTargetId != nil && !remoteStore.showFileTransferModal)
            coldStartResumeSession = RemoteSessionStore.loadLastActiveSession(maxAgeSec: 15 * 60)
            remoteStore.allowPureRelay = allowPureRelay
            remoteStore.allowCfRelay = allowCfRelay
            bridge.setAllowPureRelay(allowPureRelay)
            bridge.setAllowCfRelay(allowCfRelay)
            let trimmed = hubHttp.trimmingCharacters(in: .whitespacesAndNewlines)
            if trimmed.isEmpty || trimmed.contains("workers.dev") || trimmed.contains("typeflow.l.cd/api/qlink") || trimmed.contains("hub.qlinkapp.top:8443") {
                hubHttp = HubAccountClient.defaultHubHttp
            }
        }
        .onDisappear {
            remoteStore.micActive = false
            bridge.setMicCaptureEnabled(false, deactivateOnStop: true)
        }
        .task {
            guard showLaunchSplash else { return }
            let startNs = DispatchTime.now().uptimeNanoseconds
            let maxWaitNs: UInt64 = 450_000_000
            while !bridge.isCoreReady {
                if DispatchTime.now().uptimeNanoseconds &- startNs >= maxWaitNs {
                    break
                }
                try? await Task.sleep(nanoseconds: 16_000_000)
            }
            // Yield one frame so SwiftUI commits the real Home layout underneath before crossfading.
            await Task.yield()
            withAnimation(.easeOut(duration: 0.18)) {
                launchSplashOpacity = 0
            }
            try? await Task.sleep(nanoseconds: 190_000_000)
            showLaunchSplash = false
        }
        .task(id: "\(hubHttp)|\(authToken)|\(activeTargetId ?? "")") {
            guard !authToken.isEmpty, activeTargetId == nil else { return }
            // Parallel bootstrap: run /me, /health, and /devices concurrently at t=0ms
            // instead of a 3-RTT serial waterfall.
            let currentHub = hubHttp
            let currentToken = authToken
            let meTask = Task { try await HubAccountClient.me(hubHttp: currentHub, token: currentToken) }
            let healthTask = Task { try? await HubAccountClient.health(hubHttp: currentHub) }
            let initialDevicesTask = Task { await refreshDevices(silent: !devices.isEmpty) }
            defer {
                meTask.cancel()
                healthTask.cancel()
                initialDevicesTask.cancel()
            }

            if let h = await healthTask.value {
                let allow = h.allow_pure_relay ?? false
                let allowCf = h.allow_cf_relay ?? false
                allowPureRelay = allow
                allowCfRelay = allowCf
                remoteStore.allowPureRelay = allow
                remoteStore.allowCfRelay = allowCf
                bridge.setAllowPureRelay(allow)
                bridge.setAllowCfRelay(allowCf)
                if !allow && forceRelay { forceRelay = false }
            }
            switch await meTask.result {
            case .success(let fresh):
                currentUser = fresh
                savedDisplayName = fresh.display_name
                savedUsername = fresh.username
                savedBio = fresh.bio ?? ""
                savedAvatar = fresh.avatar ?? ""
            case .failure(let err):
                if (err as NSError).code == 401 {
                    logout()
                    showToast("服务器已更新，请重新登录")
                    return
                }
            }
            _ = await initialDevicesTask.value
            var tick = 0
            while !Task.isCancelled {
                try? await Task.sleep(nanoseconds: 10_000_000_000)
                if scenePhase != .active || activeTargetId != nil { continue }
                tick += 1
                await refreshDevices(silent: true)
                if tick % 6 == 0, let h = try? await HubAccountClient.health(hubHttp: hubHttp) {
                    let allow = h.allow_pure_relay ?? false
                    let allowCf = h.allow_cf_relay ?? false
                    allowPureRelay = allow
                    allowCfRelay = allowCf
                    remoteStore.allowPureRelay = allow
                    remoteStore.allowCfRelay = allowCf
                    bridge.setAllowPureRelay(allow)
                    bridge.setAllowCfRelay(allowCf)
                    if !allow && forceRelay { forceRelay = false }
                }
            }
        }
        .task(id: "\(hubHttp)|\(authToken)|\(bridge.localDeviceId)|\(scenePhase == .active ? "1" : "0")") {
            guard scenePhase == .active, !authToken.isEmpty, bridge.localDeviceId.hasPrefix("QL-") else { return }
            var boundOk = await ensureDeviceBound()
            var didInitialRefresh = false
            while !Task.isCancelled {
                if !boundOk {
                    boundOk = await ensureDeviceBound()
                }
                if boundOk {
                    let outcome = await HubAccountClient.heartbeatDevice(
                        hubHttp: hubHttp,
                        token: authToken,
                        deviceId: bridge.localDeviceId,
                        online: true,
                        hardware: IOSDeviceHardwareCollector.collectPayload()
                    )
                    if outcome == .ok {
                        let localId = bridge.localDeviceId
                        if let idx = devices.firstIndex(where: { $0.device_id == localId }), !devices[idx].online {
                            devices[idx].online = true
                        }
                        if var cur = selectedDevice, cur.device_id == localId, !cur.online {
                            cur.online = true
                            selectedDevice = cur
                        }
                        if !didInitialRefresh {
                            didInitialRefresh = true
                            await refreshDevices(silent: true)
                        }
                    } else if outcome == .unsupportedRoute {
                        break
                    } else if outcome == .deviceMissing {
                        boundSessionKey = ""
                        boundOk = false
                    }
                }
                try? await Task.sleep(nanoseconds: 40_000_000_000)
            }
        }
        .task(id: "\(hubHttp)|\(authToken)|\(bridge.localDeviceId)|\(scenePhase == .active ? "1" : "0")|mobile-files") {
            guard scenePhase == .active, !authToken.isEmpty, bridge.localDeviceId.hasPrefix("QL-") else { return }
            _ = await ensureDeviceBound()
            await MobileFileAgent.runLoop(
                hubHttp: hubHttp,
                token: authToken,
                deviceId: bridge.localDeviceId,
                bridge: bridge
            )
        }
        .onChange(of: scenePhase) { phase in
            if phase == .active, activeTargetId == nil {
                coldStartResumeSession = RemoteSessionStore.loadLastActiveSession(maxAgeSec: 15 * 60)
                if !authToken.isEmpty {
                    Task { await refreshDevices(silent: true) }
                }
            } else if phase == .background, !authToken.isEmpty, bridge.localDeviceId.hasPrefix("QL-") {
                let hub = hubHttp
                let tok = authToken
                let devId = bridge.localDeviceId
                var bgId: UIBackgroundTaskIdentifier = .invalid
                bgId = UIApplication.shared.beginBackgroundTask(withName: "io.qlink.ios.offline.heartbeat") {
                    if bgId != .invalid {
                        UIApplication.shared.endBackgroundTask(bgId)
                        bgId = .invalid
                    }
                }
                Task {
                    _ = await HubAccountClient.heartbeatDevice(hubHttp: hub, token: tok, deviceId: devId, online: false)
                    await MainActor.run {
                        if bgId != .invalid {
                            UIApplication.shared.endBackgroundTask(bgId)
                            bgId = .invalid
                        }
                    }
                }
            }
        }
        .task(id: "\(hubHttp)|\(autoCheckUpdate)|\(activeTargetId ?? "")") {
            guard autoCheckUpdate, activeTargetId == nil else { return }
            try? await Task.sleep(nanoseconds: 2_500_000_000)
            while !Task.isCancelled {
                if activeTargetId == nil {
                    await updateManager.checkForUpdate(hubHttp: hubHttp, manual: false, onToast: showToast)
                }
                try? await Task.sleep(nanoseconds: 4 * 60 * 60 * 1_000_000_000)
            }
        }
        .sheet(isPresented: $updateManager.showUpdateSheet) {
            AppUpdateSheet(
                manager: updateManager,
                hubHttp: hubHttp,
                onToast: showToast
            )
            .presentationDetents([.medium, .large])
            .presentationDragIndicator(.visible)
        }
    }

    private func showToast(_ msg: String) {
        DevTelemetry.logUi("toast", detail: String(msg.prefix(120)))
        withAnimation(.spring(response: 0.28, dampingFraction: 0.82)) { toastMsg = msg }
        Task {
            try? await Task.sleep(nanoseconds: 2_000_000_000)
            await MainActor.run {
                if toastMsg == msg {
                    withAnimation(.easeIn(duration: 0.2)) { toastMsg = nil }
                }
            }
        }
    }

    @discardableResult
    private func ensureDeviceBound() async -> Bool {
        guard !authToken.isEmpty, bridge.localDeviceId.hasPrefix("QL-") else { return false }
        let bindKey = "\(authToken)|\(bridge.localDeviceId)"
        if boundSessionKey == bindKey { return true }
        var accountId = currentUser?.id
        if accountId == nil || accountId?.isEmpty == true {
            if let fresh = try? await HubAccountClient.me(hubHttp: hubHttp, token: authToken) {
                currentUser = fresh
                savedDisplayName = fresh.display_name
                savedUsername = fresh.username
                savedBio = fresh.bio ?? ""
                savedAvatar = fresh.avatar ?? ""
                accountId = fresh.id
            }
        }
        guard let accountId, !accountId.isEmpty,
              let pop = bridge.signBindPop(accountId: accountId) else {
            return false
        }
        let ok = await HubAccountClient.bindDevice(
            hubHttp: hubHttp,
            token: authToken,
            deviceId: bridge.localDeviceId,
            hostname: UIDevice.current.name,
            pop: pop,
            hardware: IOSDeviceHardwareCollector.collectPayload()
        )
        if ok {
            boundSessionKey = bindKey
        }
        return ok
    }

    private func refreshDevices(silent: Bool) async {
        guard !authToken.isEmpty else { return }
        if refreshFlight.inFlight { return }
        refreshFlight.inFlight = true
        if !silent { refreshing = true }
        defer {
            refreshFlight.inFlight = false
            if !silent && refreshing { refreshing = false }
        }
        // Run bind asynchronously so listing devices never stalls behind a serial bind RTT.
        Task { _ = await ensureDeviceBound() }
        do {
            let now = Date()
            recentlyRemovedDeviceIds = recentlyRemovedDeviceIds.filter { $0.value > now }
            let rawList = try await HubAccountClient.listMyDevices(hubHttp: hubHttp, token: authToken)
            let localId = bridge.localDeviceId
            let isForeground = scenePhase == .active
            let list = rawList
                .filter { recentlyRemovedDeviceIds[$0.device_id] == nil }
                .map { dev -> AccountDevice in
                    if isForeground && dev.device_id == localId && !dev.online {
                        var copy = dev
                        copy.online = true
                        return copy
                    }
                    return dev
                }
                .sorted {
                    if $0.online != $1.online { return $0.online }
                    return ($0.is_favorite ?? false) && !($1.is_favorite ?? false)
                }
            if devices != list {
                devices = list
            }
            Self.saveCachedDevices(list)
            hasLoadedOnce = true
            if let cur = selectedDevice {
                if let updated = list.first(where: { $0.device_id == cur.device_id }) {
                    if updated != cur { selectedDevice = updated }
                } else if recentlyRemovedDeviceIds[cur.device_id] != nil {
                    selectedDevice = nil
                }
            }
        } catch {
            hasLoadedOnce = true
            if !silent && activeTargetId == nil { showToast(error.localizedDescription) }
        }
    }

    private var localDeviceDisplayName: String {
        let own = devices.first(where: { $0.device_id == bridge.localDeviceId })?.displayLabel
        if let own, !own.isEmpty { return own }
        return UIDevice.current.name.isEmpty ? "iPhone" : UIDevice.current.name
    }

    private func openAccountTerminal(_ device: AccountDevice) {
        let latest = devices.first(where: { $0.device_id == device.device_id }) ?? device
        guard latest.device_id != bridge.localDeviceId else {
            showToast("不能远程操作本机")
            return
        }
        if let reason = latest.remoteControlBlockReason {
            showToast(reason)
            return
        }
        withAnimation(.spring(response: 0.30, dampingFraction: 0.88)) {
            detailTerminalTarget = latest
        }
    }

    private func nudgeDevice(_ dev: AccountDevice) {
        let latest = devices.first(where: { $0.device_id == dev.device_id }) ?? dev
        guard latest.device_id != bridge.localDeviceId,
              !authToken.isEmpty, nudgingDeviceId != dev.device_id else { return }
        if let reason = latest.remoteControlBlockReason {
            showToast(reason)
            return
        }
        nudgingDeviceId = dev.device_id
        let hub = hubHttp
        let tok = authToken
        let fromId = bridge.localDeviceId
        let fromName = localDeviceDisplayName
        Task {
            do {
                let res = try await HubAccountClient.nudgeDevice(
                    hubHttp: hub,
                    token: tok,
                    targetDeviceId: dev.device_id,
                    fromDeviceId: fromId,
                    fromName: fromName
                )
                if res.free == true {
                    showToast(res.message ?? "设备当前空闲，可直接连接")
                    await refreshDevices(silent: true)
                } else {
                    showToast(res.message ?? "已提醒正在控制此设备的「\(dev.controllerDisplayName)」")
                }
            } catch {
                showToast(error.localizedDescription)
            }
            try? await Task.sleep(nanoseconds: 3_200_000_000)
            if nudgingDeviceId == dev.device_id {
                nudgingDeviceId = nil
            }
        }
    }

    @MainActor
    private func removeAccountDevice(_ dev: AccountDevice) async -> String? {
        let targetId = dev.device_id
        guard targetId != bridge.localDeviceId else {
            let msg = "无法移除当前本机设备"
            showToast(msg)
            return msg
        }
        do {
            try await HubAccountClient.unbindDevice(hubHttp: hubHttp, token: authToken, deviceId: targetId)
            recentlyRemovedDeviceIds[targetId] = Date().addingTimeInterval(15)
            IOSRecentConnectionStore.remove(deviceId: targetId)
            withAnimation(.spring(response: 0.34, dampingFraction: 0.86)) {
                devices.removeAll { $0.device_id == targetId }
                if selectedDevice?.device_id == targetId {
                    selectedDevice = nil
                }
            }
            showToast("已从账号中移除设备")
            Task { await refreshDevices(silent: true) }
            return nil
        } catch {
            let msg = error.localizedDescription
            showToast("移除失败：\(msg)")
            return msg
        }
    }

    private func executeOutsideRemotePower(device: AccountDevice, action: String) {
        let latest = devices.first(where: { $0.device_id == device.device_id }) ?? device
        guard latest.device_id != bridge.localDeviceId else {
            showToast("不能远程操作本机")
            return
        }
        if let reason = latest.remoteControlBlockReason {
            showToast(reason)
            return
        }
        let verb = action == "reboot" ? "重启" : "关机"
        if bridge.isConnected && activeTargetId == device.device_id {
            let code = action == "reboot" ? QLINK_HOST_ACTION_REBOOT : QLINK_HOST_ACTION_SHUTDOWN
            bridge.sendHostCommand(action: code, enabled: true)
            showToast("已下发\(verb)指令")
            return
        }
        guard !authToken.isEmpty else {
            showToast("请先登录账号")
            return
        }
        let hub = hubHttp
        let tok = authToken
        let fromId = bridge.localDeviceId
        Task {
            do {
                let msg = try await HubAccountClient.powerDevice(
                    hubHttp: hub,
                    token: tok,
                    targetDeviceId: device.device_id,
                    action: action,
                    fromDeviceId: fromId
                )
                showToast(msg)
                try? await Task.sleep(nanoseconds: 2_500_000_000)
                await refreshDevices(silent: true)
            } catch {
                showToast(error.localizedDescription)
            }
        }
    }

    private func startRemoteSession(
        targetId: String,
        title: String,
        viewOnly: Bool,
        muteOverride: Bool? = nil,
        forceRelayOverride: Bool? = nil,
        relayAssistOverride: Bool? = nil,
        assistCode: String? = nil,
        preserveAssistCode: Bool = false,
        launchAppTarget: String? = nil,
        forceTakeover: Bool = false,
        isAssist: Bool = false
    ) {
        let hub = hubHttp
        let tok = authToken
        let ctrlId = bridge.localDeviceId
        let ctrlName = localDeviceDisplayName

        // Initial known-account entries must not confuse mobile heartbeat with host availability.
        // Existing-session reconnects may target a host temporarily absent during restart, and
        // unknown assist invite targets are authorized by their own server-side flow.
        guard targetId != ctrlId else {
            showToast("不能远程控制本机")
            return
        }
        let hasExplicitAssistCode = assistCode?.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty == false
        if !preserveAssistCode && !isAssist && !hasExplicitAssistCode,
           let knownDevice = devices.first(where: { $0.device_id == targetId }),
           let reason = knownDevice.remoteControlBlockReason {
            showToast(reason)
            return
        }

        Task {
            if !preserveAssistCode && !tok.isEmpty && !ctrlId.isEmpty {
                _ = await ensureDeviceBound()
                if forceTakeover {
                    _ = await HubAccountClient.controlSession(
                        hubHttp: hub,
                        token: tok,
                        targetDeviceId: targetId,
                        action: "force_disconnect",
                        controllerDeviceId: ctrlId,
                        controllerName: ctrlName
                    )
                }
                let lease = await HubAccountClient.controlSession(
                    hubHttp: hub,
                    token: tok,
                    targetDeviceId: targetId,
                    action: "acquire",
                    controllerDeviceId: ctrlId,
                    controllerName: ctrlName
                )
                if !forceTakeover && lease?.busy == true {
                    let holder = lease?.controlled_by_name ?? "另一台设备"
                    showToast("设备正在被「\(holder)」控制中，可点击提醒对方或强制接管")
                    await refreshDevices(silent: true)
                    return
                }
            }

            let canUseRelay = allowPureRelay || allowCfRelay
            if forceRelayOverride == true && !canUseRelay {
                showToast("中转服务维护中，暂不可用")
                return
            }
            // Strictly separate Forced Relay (Settings `forceRelay` / explicit override) from
            // Relay-Assisted P2P ("优化连接" in-session drawer toggle).
            let effectiveForceRelay: Bool
            if let override = forceRelayOverride {
                effectiveForceRelay = override && canUseRelay
            } else {
                effectiveForceRelay = allowPureRelay && forceRelay
            }
            let effectiveRelayAssist = (relayAssistOverride ?? false) && !effectiveForceRelay
            if !effectiveForceRelay {
                permissionsManager.probeLocalNetworkIfNeeded()
            }
            sessionRelayBoost = effectiveRelayAssist
            remoteStore.isExiting = false
            remoteStore.micActive = false
            bridge.setMicCaptureEnabled(false)
            let resolvedTargetOs = devices.first(where: { $0.device_id == targetId })?.os_name ?? ""
            if !resolvedTargetOs.isEmpty || activeTargetId != targetId {
                activeTargetOsName = resolvedTargetOs
            }
            activeTargetId = targetId
            activeTargetName = title
            activeViewOnly = viewOnly
            pendingLaunchAppTarget = launchAppTarget?.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty == false
                ? launchAppTarget?.trimmingCharacters(in: .whitespacesAndNewlines)
                : nil
            let muted = muteOverride ?? defaultMuted
            audioMuted = muted
            bridge.audioOutputMuted = muted
            if !preserveAssistCode {
                bridge.setAssistCode(assistCode ?? "")
            }
            let effectiveAssistSession = preserveAssistCode
                ? (remoteStore.isAssistSession || isAssist)
                : (isAssist || !(assistCode?.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ?? true))
            remoteStore.loadQualityMemory(for: targetId)
            remoteStore.isAssistSession = effectiveAssistSession
            remoteStore.allowPureRelay = allowPureRelay
            remoteStore.allowCfRelay = allowCfRelay
            remoteStore.viewOnly = viewOnly
            remoteStore.soundEnabled = !muted
            remoteStore.forceRelayBoost = effectiveRelayAssist
            remoteStore.showDrawer = false
            remoteStore.showKeyboard = false
            remoteStore.isPipMode = false
            remoteStore.controlNudgeBanner = nil
            remoteStore.inlineToast = nil
            remoteStore.isLandscape = QlinkOrientationManager.isCurrentWindowLandscape()
            remoteStore.toolbarCollapsed = (remoteStore.autoHideToolbar == .always)
            UIApplication.shared.isIdleTimerDisabled = keepScreenAwake
            let wsUrl = HubAccountClient.httpToWs(hub)
            IOSRecentConnectionStore.record(deviceId: targetId, alias: title, assistCode: assistCode)
            if !effectiveAssistSession {
                RemoteSessionStore.saveLastActiveSession(deviceId: targetId, name: title)
            }
            coldStartResumeSession = nil
            bridge.setSenderName(ctrlName)
            bridge.setForceTakeover(forceTakeover)
            bridge.connect(hubUrl: wsUrl, targetId: targetId, forceRelay: effectiveForceRelay, relayAssist: effectiveRelayAssist, allowPureRelay: allowPureRelay, allowCfRelay: allowCfRelay)

            // Maintain exclusive control lease & listen for incoming nudge capsules ("C 想控制此设备")
            // Keep heartbeating while session view is open (never permanently abort on transient reconnect!).
            controlLeaseTask?.cancel()
            controlLeaseTask = Task {
                // Fast-path launch-app delivery as soon as session connects (polls every 150ms for up to 12s)
                if let appToLaunch = await MainActor.run(body: { pendingLaunchAppTarget }) {
                    for _ in 0..<80 {
                        guard !Task.isCancelled else { break }
                        let ready = await MainActor.run { bridge.isConnected }
                        if ready {
                            await MainActor.run {
                                if pendingLaunchAppTarget == appToLaunch {
                                    pendingLaunchAppTarget = nil
                                    bridge.sendHostCommand(action: Int32(QLINK_HOST_ACTION_LAUNCH_APP), enabled: true, arg: appToLaunch)
                                }
                            }
                            break
                        }
                        try? await Task.sleep(nanoseconds: 150_000_000)
                    }
                }
                while !Task.isCancelled {
                    try? await Task.sleep(nanoseconds: 5_000_000_000)
                    guard !Task.isCancelled, !tok.isEmpty, !ctrlId.isEmpty else { break }
                    let stillInSession = await MainActor.run { activeTargetId == targetId }
                    if !stillInSession { break }
                    let connectedNow = await MainActor.run { bridge.isConnected }
                    if !connectedNow { continue }
                    if let res = await HubAccountClient.controlSession(
                        hubHttp: hub,
                        token: tok,
                        targetDeviceId: targetId,
                        action: "heartbeat",
                        controllerDeviceId: ctrlId,
                        controllerName: ctrlName
                    ), let nudges = res.nudges, !nudges.isEmpty {
                        for n in nudges {
                            withAnimation(.spring(response: 0.30, dampingFraction: 0.84)) {
                                remoteStore.showControlNudge(n.from_name)
                            }
                        }
                    }
                }
            }
        }
    }

    private func exitRemoteSession() {
        RemoteSessionStore.clearLastActiveSession()
        coldStartResumeSession = nil
        controlLeaseTask?.cancel()
        controlLeaseTask = nil
        if let prevTarget = activeTargetId, !authToken.isEmpty, !bridge.localDeviceId.isEmpty {
            let hub = hubHttp
            let tok = authToken
            let ctrlId = bridge.localDeviceId
            let ctrlName = localDeviceDisplayName
            Task {
                _ = await HubAccountClient.controlSession(
                    hubHttp: hub,
                    token: tok,
                    targetDeviceId: prevTarget,
                    action: "release",
                    controllerDeviceId: ctrlId,
                    controllerName: ctrlName
                )
                await refreshDevices(silent: true)
            }
        }
        // Phase 1: Suppress connecting overlay & overlays, restore portrait upfront, and dissolve
        // remote layer cleanly over solid Home screen (zero cross-fade ghosting / double-rotation flash!).
        let pendingExitToast = remoteStore.inlineToast
        remoteStore.inlineToast = nil
        remoteStore.isExiting = true
        remoteStore.micActive = false
        bridge.setMicCaptureEnabled(false, deactivateOnStop: true)
        remoteStore.showKeyboard = false
        remoteStore.showDrawer = false
        remoteStore.controlNudgeBanner = nil
        if let pendingExitToast, !pendingExitToast.isEmpty {
            showToast(pendingExitToast)
        }
        sessionRelayBoost = false
        remoteStore.forceRelayBoost = false
        UIApplication.shared.isIdleTimerDisabled = false
        bridge.audioEngine.stop()
        if QlinkOrientationManager.isPad {
            QlinkOrientationManager.resetToHomeDefault()
        } else if remoteStore.isLandscape {
            remoteStore.isLandscape = false
            QlinkOrientationManager.setLandscape(false)
        }
        let hadVideoFrame = bridge.isConnected && bridge.hasFirstVideoFrame
        if hadVideoFrame {
            withAnimation(.easeOut(duration: 0.15)) {
                activeTargetId = nil
            }
        } else {
            // Exiting while still on the black connecting overlay: dismiss immediately without opacity
            // cross-fade so "同步桌面画面..." never ghosts over the Home screen!
            activeTargetId = nil
        }
        // Phase 2: Disconnect network & flush display layer right after the 150ms dissolve completes
        // so the frozen last video frame never flashes black/disconnected mid-transition.
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.17) {
            guard activeTargetId == nil else { return }
            remoteStore.micActive = false
            bridge.disconnect()
            bridge.videoController.flush()
            remoteStore.isExiting = false
        }
    }

    private func verifyQrDetected(_ raw: String) async -> QRVerifyResult {
        do {
            let info = try await HubAccountClient.qrScan(hubHttp: hubHttp, token: authToken, qrRaw: raw)
            withAnimation(.spring(response: 0.36, dampingFraction: 0.86)) {
                pendingQrAuth = info
            }
            return .success
        } catch let nsErr as NSError where nsErr.code == 401 {
            logout()
            showToast("当前登录令牌已失效，请重新登录后再扫码")
            return .failure("登录令牌已失效，请重新登录后再扫码")
        } catch {
            return .failure(error.localizedDescription)
        }
    }

    #if compiler(>=6.2)
    /// Official Apple iOS 26 Native Liquid Glass TabView (system optical refraction,
    /// magnifying glass sliding lens thumb, interactive drag scrubbing & scroll minimization).
    @available(iOS 26.0, *)
    private var nativeLiquidGlassTabShell: some View {
        TabView(selection: $activeTab) {
            Tab("设备", systemImage: "laptopcomputer.and.iphone", value: 0) {
                ZStack {
                    qBgCanvas.ignoresSafeArea()
                    IOSControllableDevicesTab(
                        devices: devices,
                        localDeviceId: bridge.localDeviceId,
                        hasLoadedOnce: hasLoadedOnce,
                        refreshing: refreshing,
                        nudgingDeviceId: nudgingDeviceId,
                        permissionsManager: permissionsManager,
                        resumeSession: coldStartResumeSession,
                        onDismissResume: {
                            RemoteSessionStore.clearLastActiveSession()
                            withAnimation(.spring(response: 0.28, dampingFraction: 0.86)) {
                                coldStartResumeSession = nil
                            }
                        },
                        onRefresh: { await refreshDevices(silent: false) },
                        onSelect: { dev in
                            withAnimation(.spring(response: 0.36, dampingFraction: 0.86)) {
                                selectedDevice = dev
                            }
                            Task { await refreshDevices(silent: true) }
                        },
                        onQuickConnect: { dev in
                            startRemoteSession(targetId: dev.device_id, title: dev.displayLabel, viewOnly: false, isAssist: false)
                        },
                        onNudge: { dev in nudgeDevice(dev) },
                        onDelete: { dev in
                            Task { _ = await removeAccountDevice(dev) }
                        },
                        onScanQr: {
                            withAnimation(.spring(response: 0.32, dampingFraction: 0.86)) {
                                showQrScanner = true
                            }
                        }
                    )
                }
            }

            Tab("协助", systemImage: "square.grid.2x2", value: 1) {
                ZStack {
                    qBgCanvas.ignoresSafeArea()
                    IOSRemoteAssistTab(
                        favorites: devices.filter { $0.is_favorite ?? false },
                        localDeviceId: bridge.localDeviceId,
                        permissionsManager: permissionsManager,
                        onConnectPartner: { pid, code in
                            startRemoteSession(targetId: pid, title: pid, viewOnly: false, assistCode: code, isAssist: true)
                        },
                        onOpenDevice: { dev in
                            withAnimation(.spring(response: 0.36, dampingFraction: 0.86)) {
                                selectedDevice = dev
                            }
                        }
                    )
                }
            }

            Tab("文件", systemImage: "folder", value: 2) {
                ZStack {
                    qBgCanvas.ignoresSafeArea()
                    IOSFileTransferView(
                        bridge: bridge,
                        hubHttp: hubHttp,
                        authToken: authToken,
                        devices: devices,
                        localDeviceId: bridge.localDeviceId,
                        onToast: showToast
                    )
                }
            }

            Tab("我的", systemImage: "person", value: 3) {
                ZStack {
                    qBgCanvas.ignoresSafeArea()
                    IOSProfileTab(
                        user: currentUser,
                        token: authToken,
                        displayName: savedDisplayName.isEmpty ? savedUsername : savedDisplayName,
                        username: savedUsername,
                        savedBio: savedBio,
                        savedAvatar: savedAvatar,
                        localDeviceId: bridge.localDeviceId,
                        hubHttp: $hubHttp,
                        forceRelay: $forceRelay,
                        allowPureRelay: allowPureRelay,
                        allowCfRelay: allowCfRelay,
                        defaultMuted: $defaultMuted,
                        keepScreenAwake: $keepScreenAwake,
                        showHud: $showHud,
                        showMouseButtons: $showMouseButtons,
                        onAllowPureRelayChanged: { allow in
                            allowPureRelay = allow
                            remoteStore.allowPureRelay = allow
                            bridge.setAllowPureRelay(allow)
                            if !allow && forceRelay { forceRelay = false }
                        },
                        onAllowCfRelayChanged: { allow in
                            allowCfRelay = allow
                            remoteStore.allowCfRelay = allow
                            bridge.setAllowCfRelay(allow)
                        },
                        onUserUpdated: { updated, newTok in
                            currentUser = updated
                            savedDisplayName = updated.display_name
                            savedUsername = updated.username
                            savedBio = updated.bio ?? ""
                            savedAvatar = updated.avatar ?? ""
                            if let newTok { authToken = newTok }
                        },
                        onSavedHub: {
                            showToast("已保存")
                            Task { await refreshDevices(silent: false) }
                        },
                        onScanQr: {
                            withAnimation(.spring(response: 0.32, dampingFraction: 0.86)) {
                                showQrScanner = true
                            }
                        },
                        updateManager: updateManager,
                        permissionsManager: permissionsManager,
                        autoCheckUpdate: $autoCheckUpdate,
                        onSubPageActiveChanged: { active in
                            profileSubPageActive = active
                        },
                        onToast: showToast,
                        onLogout: logout
                    )
                }
                .toolbar(profileSubPageActive ? .hidden : .visible, for: .tabBar)
            }
        }
        .tint(qBrandBlue)
        .tabBarMinimizeBehavior(.never)
    }
    #endif

    /// Fallback floating pill shell for iOS 16–18 devices.
    private var legacyTabShell: some View {
        ZStack(alignment: .bottom) {
            Group {
                if activeTab == 0 {
                    IOSControllableDevicesTab(
                        devices: devices,
                        localDeviceId: bridge.localDeviceId,
                        hasLoadedOnce: hasLoadedOnce,
                        refreshing: refreshing,
                        nudgingDeviceId: nudgingDeviceId,
                        permissionsManager: permissionsManager,
                        resumeSession: coldStartResumeSession,
                        onDismissResume: {
                            RemoteSessionStore.clearLastActiveSession()
                            withAnimation(.spring(response: 0.28, dampingFraction: 0.86)) {
                                coldStartResumeSession = nil
                            }
                        },
                        onRefresh: { await refreshDevices(silent: false) },
                        onSelect: { dev in
                            withAnimation(.spring(response: 0.36, dampingFraction: 0.86)) {
                                selectedDevice = dev
                            }
                            Task { await refreshDevices(silent: true) }
                        },
                        onQuickConnect: { dev in
                            startRemoteSession(targetId: dev.device_id, title: dev.displayLabel, viewOnly: false, isAssist: false)
                        },
                        onNudge: { dev in nudgeDevice(dev) },
                        onDelete: { dev in
                            Task { _ = await removeAccountDevice(dev) }
                        },
                        onScanQr: {
                            withAnimation(.spring(response: 0.34, dampingFraction: 0.86)) {
                                showQrScanner = true
                            }
                        }
                    )
                } else if activeTab == 1 {
                    IOSRemoteAssistTab(
                        favorites: devices.filter { $0.is_favorite ?? false },
                        localDeviceId: bridge.localDeviceId,
                        permissionsManager: permissionsManager,
                        onConnectPartner: { pid, code in
                            startRemoteSession(targetId: pid, title: pid, viewOnly: false, assistCode: code, isAssist: true)
                        },
                        onOpenDevice: { dev in
                            withAnimation(.spring(response: 0.36, dampingFraction: 0.86)) {
                                selectedDevice = dev
                            }
                        }
                    )
                } else if activeTab == 2 {
                    IOSFileTransferView(
                        bridge: bridge,
                        hubHttp: hubHttp,
                        authToken: authToken,
                        devices: devices,
                        localDeviceId: bridge.localDeviceId,
                        onToast: showToast
                    )
                } else {
                    IOSProfileTab(
                        user: currentUser,
                        token: authToken,
                        displayName: savedDisplayName.isEmpty ? savedUsername : savedDisplayName,
                        username: savedUsername,
                        savedBio: savedBio,
                        savedAvatar: savedAvatar,
                        localDeviceId: bridge.localDeviceId,
                        hubHttp: $hubHttp,
                        forceRelay: $forceRelay,
                        allowPureRelay: allowPureRelay,
                        allowCfRelay: allowCfRelay,
                        defaultMuted: $defaultMuted,
                        keepScreenAwake: $keepScreenAwake,
                        showHud: $showHud,
                        showMouseButtons: $showMouseButtons,
                        onAllowPureRelayChanged: { allow in
                            allowPureRelay = allow
                            remoteStore.allowPureRelay = allow
                            bridge.setAllowPureRelay(allow)
                            if !allow && forceRelay { forceRelay = false }
                        },
                        onAllowCfRelayChanged: { allow in
                            allowCfRelay = allow
                            remoteStore.allowCfRelay = allow
                            bridge.setAllowCfRelay(allow)
                        },
                        onUserUpdated: { updated, newTok in
                            currentUser = updated
                            savedDisplayName = updated.display_name
                            savedUsername = updated.username
                            savedBio = updated.bio ?? ""
                            savedAvatar = updated.avatar ?? ""
                            if let newTok { authToken = newTok }
                        },
                        onSavedHub: {
                            showToast("已保存")
                            Task { await refreshDevices(silent: false) }
                        },
                        onScanQr: { showQrScanner = true },
                        updateManager: updateManager,
                        permissionsManager: permissionsManager,
                        autoCheckUpdate: $autoCheckUpdate,
                        onSubPageActiveChanged: { active in
                            withAnimation(.spring(response: 0.28, dampingFraction: 0.88)) {
                                profileSubPageActive = active
                            }
                        },
                        onToast: showToast,
                        onLogout: logout
                    )
                }
            }
            .padding(.bottom, (activeTab == 3 && profileSubPageActive) ? 0 : 82)
            // No crossfade animation on tab content Group: eliminates overlapping text ghosting
            // ("远程协文件传输" / "可控设备 协助") while keeping the Dock glass lens spring buttery smooth!

            if !(activeTab == 3 && profileSubPageActive) {
                IOSLiquidGlassTabBar(activeTab: activeTab) { idx in
                    activeTab = idx
                }
                .frame(maxWidth: QlinkOrientationManager.isPad ? 440 : .infinity)
                .padding(.horizontal, 18)
                .padding(.bottom, QlinkOrientationManager.isPad ? 14 : 12)
                .ignoresSafeArea(.keyboard, edges: .bottom)
                .transition(.move(edge: .bottom).combined(with: .opacity))
            }
        }
    }

    private static let cachedDevicesDefaultsKey = "qlink_v2_cached_devices_v1"

    private static func loadCachedDevicesIfAuthenticated() -> [AccountDevice] {
        let token = UserDefaults.standard.string(forKey: "qlink_v2_auth_token") ?? ""
        guard !token.isEmpty,
              let data = UserDefaults.standard.data(forKey: cachedDevicesDefaultsKey),
              let decoded = try? JSONDecoder().decode([AccountDevice].self, from: data) else {
            return []
        }
        return decoded
    }

    private static func saveCachedDevices(_ list: [AccountDevice]) {
        if let data = try? JSONEncoder().encode(list) {
            UserDefaults.standard.set(data, forKey: cachedDevicesDefaultsKey)
        }
    }

    private static func clearCachedDevices() {
        UserDefaults.standard.removeObject(forKey: cachedDevicesDefaultsKey)
    }

    private static func applyWindowInterfaceStyle(dark: Bool) {
        let style: UIUserInterfaceStyle = dark ? .dark : .light
        for scene in UIApplication.shared.connectedScenes.compactMap({ $0 as? UIWindowScene }) {
            for window in scene.windows {
                window.overrideUserInterfaceStyle = style
            }
        }
    }

    private func logout() {
        let oldHub = hubHttp
        let oldTok = authToken
        let devId = bridge.localDeviceId
        if !oldTok.isEmpty && devId.hasPrefix("QL-") {
            Task {
                _ = await HubAccountClient.heartbeatDevice(hubHttp: oldHub, token: oldTok, deviceId: devId, online: false)
            }
        }
        exitRemoteSession()
        // Account logout retires independent files/PTY/grants immediately, not only the desktop.
        bridge.disconnectAll()
        Self.clearCachedDevices()
        withAnimation(.spring(response: 0.34, dampingFraction: 0.86)) {
            profileSubPageActive = false
            selectedDevice = nil
            pendingQrAuth = nil
            showQrScanner = false
            authToken = ""
            currentUser = nil
            savedUsername = ""
            savedDisplayName = ""
            savedBio = ""
            savedAvatar = ""
            devices = []
            hasLoadedOnce = false
            boundSessionKey = ""
            recentlyRemovedDeviceIds = [:]
        }
    }
}

// MARK: - 1. Minimalist Apple iOS Login Screen (Exact Image 6 Design)
private struct IOSLoginView: View {
    @Binding var hubHttp: String
    let onLoggedIn: (String, AccountUser) -> Void
    let onToast: (String) -> Void

    @State private var modeOtp = true
    @State private var isRegister = false
    @State private var resetMode = false
    @State private var identifier = ""
    @State private var otpCode = ""
    @State private var password = ""
    @State private var totpRequired = false
    @State private var totpCode = ""
    @State private var showPassword = false
    @State private var agreed = true
    @State private var busy = false
    @State private var countdown = 0
    @State private var sentHint: String?
    @State private var activeLegalDoc: IOSLegalDocKind? = nil
    // iPad QR Code Login state
    @State private var padPortraitUseQr = true
    @State private var qrId: String? = nil
    @State private var qrPollSecret: String? = nil
    @State private var qrImage: UIImage? = nil
    @State private var qrStatus: String = "loading" // loading | pending | scanned | expired | error
    @State private var qrErrorText: String? = nil
    @State private var qrSessionNonce: Int = 0

    private static func makeQrImage(from text: String) -> UIImage? {
        guard let data = text.data(using: .utf8),
              let filter = CIFilter(name: "CIQRCodeGenerator") else { return nil }
        filter.setValue(data, forKey: "inputMessage")
        filter.setValue("M", forKey: "inputCorrectionLevel")
        guard let output = filter.outputImage else { return nil }
        let scaled = output.transformed(by: CGAffineTransform(scaleX: 9, y: 9))
        let context = CIContext()
        guard let cgImg = context.createCGImage(scaled, from: scaled.extent) else { return nil }
        return UIImage(cgImage: cgImg)
    }

    private func startQrLoginSession() async {
        qrStatus = "loading"
        qrErrorText = nil
        qrImage = nil
        let devName = UIDevice.current.name.isEmpty ? "iPad" : UIDevice.current.name
        do {
            let res = try await HubAccountClient.qrCreate(hubHttp: hubHttp, deviceName: devName, osName: "iPadOS")
            qrId = res.qr_id
            qrPollSecret = res.poll_secret
            qrImage = Self.makeQrImage(from: res.qr_uri)
            qrStatus = "pending"
            while !Task.isCancelled {
                try? await Task.sleep(nanoseconds: 1_500_000_000)
                if Task.isCancelled { break }
                guard let id = qrId, let sec = qrPollSecret else { break }
                guard let st = try? await HubAccountClient.qrStatus(hubHttp: hubHttp, qrId: id, pollSecret: sec) else {
                    continue
                }
                switch st.status {
                case "confirmed":
                    if let tok = st.token, let u = st.user {
                        onLoggedIn(tok, u)
                        return
                    }
                case "scanned":
                    qrStatus = "scanned"
                case "cancelled", "expired":
                    qrStatus = "expired"
                    return
                default:
                    qrStatus = "pending"
                }
            }
        } catch {
            qrStatus = "error"
            qrErrorText = error.localizedDescription
        }
    }

    private var iPadQrLoginCard: some View {
        VStack(spacing: 16) {
            VStack(spacing: 5) {
                HStack(spacing: 6) {
                    Image(systemName: "qrcode")
                        .font(.system(size: 16, weight: .semibold))
                        .foregroundStyle(qBrandBlue)
                    Text("手机扫码登录")
                        .font(.system(size: 19, weight: .bold))
                        .foregroundStyle(qTextPrimary)
                }
                Text("打开手机端 Qlink，点击右上角扫一扫快速授权")
                    .font(.system(size: 13))
                    .foregroundStyle(qTextSecondary)
                    .multilineTextAlignment(.center)
            }

            ZStack {
                RoundedRectangle(cornerRadius: 18, style: .continuous)
                    .fill(Color(red: 0.97, green: 0.975, blue: 0.99))
                    .frame(width: 204, height: 204)
                    .overlay(
                        RoundedRectangle(cornerRadius: 18, style: .continuous)
                            .strokeBorder(Color.black.opacity(0.06), lineWidth: 1)
                    )

                if let img = qrImage {
                    Image(uiImage: img)
                        .interpolation(.none)
                        .resizable()
                        .scaledToFit()
                        .frame(width: 176, height: 176)
                        .opacity(qrStatus == "expired" ? 0.2 : 1.0)
                } else if qrStatus == "loading" {
                    ProgressView()
                } else {
                    VStack(spacing: 8) {
                        Image(systemName: "wifi.exclamationmark")
                            .font(.system(size: 26))
                            .foregroundStyle(qTextSecondary)
                        Text(qrErrorText ?? "二维码加载失败")
                            .font(.caption)
                            .foregroundStyle(qTextSecondary)
                            .multilineTextAlignment(.center)
                            .padding(.horizontal, 12)
                    }
                }

                if qrStatus == "scanned" {
                    VStack(spacing: 6) {
                        Image(systemName: "checkmark.circle.fill")
                            .font(.system(size: 34))
                            .foregroundStyle(Color(red: 0.10, green: 0.68, blue: 0.34))
                        Text("已扫描，请在手机确认")
                            .font(.caption.weight(.semibold))
                            .foregroundStyle(qTextPrimary)
                    }
                    .padding(14)
                    .background(.ultraThinMaterial, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
                } else if qrStatus == "expired" || qrStatus == "error" {
                    Button {
                        qrSessionNonce &+= 1
                    } label: {
                        Label("刷新二维码", systemImage: "arrow.clockwise")
                            .font(.subheadline.weight(.semibold))
                            .foregroundStyle(.white)
                            .padding(.horizontal, 16)
                            .padding(.vertical, 9)
                            .background(qBrandBlue, in: Capsule())
                    }
                    .buttonStyle(AppleSpringButtonStyle())
                }
            }

            Button {
                qrSessionNonce &+= 1
            } label: {
                Label("重新生成二维码", systemImage: "arrow.clockwise")
                    .font(.footnote.weight(.medium))
                    .foregroundStyle(qBrandBlue)
            }
            .buttonStyle(.plain)
        }
        .padding(24)
        .frame(maxWidth: .infinity)
        .background(
            RoundedRectangle(cornerRadius: 22, style: .continuous)
                .fill(Color.white)
                .shadow(color: Color.black.opacity(0.04), radius: 14, y: 4)
        )
        .task(id: qrSessionNonce) {
            await startQrLoginSession()
        }
    }

    private func validateEmailOnly(_ raw: String) -> String? {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return "请输入邮箱地址" }
        let digits = trimmed.replacingOccurrences(of: " ", with: "").replacingOccurrences(of: "-", with: "")
        if digits.range(of: #"^(1[3-9]\d{9}|\+[1-9]\d{7,14})$"#, options: .regularExpression) != nil {
            return "手机号登录暂已下线，请使用邮箱登录"
        }
        guard trimmed.range(of: #"^[^\s@]+@[^\s@]+\.[^\s@]+$"#, options: .regularExpression) != nil else {
            return "请输入有效的邮箱地址"
        }
        return nil
    }

    var body: some View {
        GeometryReader { loginGeo in
            let isPad = QlinkOrientationManager.isPad
            let isPadLandscape = isPad && loginGeo.size.width > loginGeo.size.height && loginGeo.size.width >= 780
            let isPadWide = loginGeo.size.width >= 600
            ZStack(alignment: .bottom) {
                Color(red: 0.96, green: 0.965, blue: 0.98).ignoresSafeArea()

                ScrollView(showsIndicators: false) {
                    VStack(spacing: 0) {
                        // Top Brand Header
                        VStack(spacing: 12) {
                            QlinkLogoView(size: isPadWide ? 80 : 76)
                            Text("Qlink")
                                .font(.system(size: isPadWide ? 32 : 29, weight: .bold))
                                .foregroundStyle(qTextPrimary)
                            Text(
                                resetMode
                                    ? "输入邮箱重置密码"
                                    : (isPad && !isPadLandscape && padPortraitUseQr
                                        ? "使用手机端扫码，快速安全登录 iPad"
                                        : (modeOtp ? "使用邮箱验证码继续" : (isRegister ? "使用邮箱创建 Qlink 账号" : "使用邮箱或账号密码继续")))
                            )
                            .font(.system(size: 14.5))
                            .foregroundStyle(qTextSecondary)
                        }
                        .padding(.top, isPadWide ? 24 : 56)
                        .padding(.bottom, isPad ? 24 : 30)

                        if isPad && !isPadLandscape && !resetMode {
                            HStack(spacing: 4) {
                                Button {
                                    withAnimation(.spring(response: 0.25, dampingFraction: 0.85)) { padPortraitUseQr = true }
                                } label: {
                                    Text("扫码登录")
                                        .font(.subheadline.weight(padPortraitUseQr ? .semibold : .medium))
                                        .foregroundStyle(padPortraitUseQr ? qBrandBlue : qTextSecondary)
                                        .frame(maxWidth: .infinity)
                                        .padding(.vertical, 9)
                                        .background(padPortraitUseQr ? Color.white : Color.clear, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                                }
                                .buttonStyle(.plain)

                                Button {
                                    withAnimation(.spring(response: 0.25, dampingFraction: 0.85)) { padPortraitUseQr = false }
                                } label: {
                                    Text("邮箱登录")
                                        .font(.subheadline.weight(!padPortraitUseQr ? .semibold : .medium))
                                        .foregroundStyle(!padPortraitUseQr ? qBrandBlue : qTextSecondary)
                                        .frame(maxWidth: .infinity)
                                        .padding(.vertical, 9)
                                        .background(!padPortraitUseQr ? Color.white : Color.clear, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                                }
                                .buttonStyle(.plain)
                            }
                            .padding(4)
                            .background(Color.black.opacity(0.05), in: RoundedRectangle(cornerRadius: 13, style: .continuous))
                            .padding(.bottom, 20)
                        }

                        if isPad && !isPadLandscape && !resetMode && padPortraitUseQr {
                            iPadQrLoginCard
                        } else if isPadLandscape && !resetMode {
                            HStack(alignment: .center, spacing: 26) {
                                iPadQrLoginCard
                                    .frame(width: 310)

                                VStack(spacing: 0) {
                                    emailAuthFormBody
                                }
                                .frame(maxWidth: 400)
                            }
                        } else {
                            emailAuthFormBody
                        }
                    }
                    .frame(maxWidth: isPadLandscape && !resetMode ? 760 : (isPadWide ? 440 : .infinity))
                    .padding(.horizontal, 24)
                    .padding(.bottom, resetMode ? 28 : 72)
                    .frame(maxWidth: .infinity, minHeight: isPadWide ? max(420, loginGeo.size.height - (resetMode ? 32 : 84)) : 0, alignment: isPadWide ? .center : .top)
                }
                .scrollDismissesKeyboard(.interactively)

            // Bottom Anchored Agreement Bar (stays pinned at screen bottom behind keyboard)
            if !resetMode {
                HStack(spacing: 6) {
                    Button {
                        agreed.toggle()
                    } label: {
                        HStack(spacing: 6) {
                            Image(systemName: agreed ? "checkmark.square.fill" : "square")
                                .font(.system(size: 16))
                                .foregroundStyle(agreed ? qBrandBlue : qTextSecondary.opacity(0.7))
                            Text("同意")
                                .font(.system(size: 13))
                                .foregroundStyle(qTextSecondary)
                        }
                    }
                    .buttonStyle(.plain)
                    Button("《用户协议》") { activeLegalDoc = .terms }
                        .font(.system(size: 13))
                        .foregroundStyle(qBrandBlue)
                        .buttonStyle(.plain)
                    Text("与")
                        .font(.system(size: 13))
                        .foregroundStyle(qTextSecondary)
                    Button("《隐私政策》") { activeLegalDoc = .privacy }
                        .font(.system(size: 13))
                        .foregroundStyle(qBrandBlue)
                        .buttonStyle(.plain)
                }
                .padding(.vertical, 16)
                .frame(maxWidth: .infinity)
                .background(Color(red: 0.96, green: 0.965, blue: 0.98))
                .ignoresSafeArea(.keyboard, edges: .bottom)
            }
            }
        }
        .sheet(item: $activeLegalDoc) { kind in
            IOSLegalDocumentSheet(kind: kind) {
                agreed = true
                activeLegalDoc = nil
            }
        }
        .task(id: countdown) {
            if countdown > 0 {
                try? await Task.sleep(nanoseconds: 1_000_000_000)
                countdown = max(0, countdown - 1)
            }
        }
    }

    @ViewBuilder
    private var emailAuthFormBody: some View {
        VStack(spacing: 0) {
            TextField(
                modeOtp || resetMode || isRegister ? "请输入邮箱地址" : "邮箱或账号",
                text: $identifier
            )
            .font(.system(size: 16))
            .textInputAutocapitalization(.never)
            .autocorrectionDisabled()
            .keyboardType(.emailAddress)
            .padding(.horizontal, 18)
            .frame(height: 54)

            Divider()
                .padding(.leading, 18)

            if modeOtp || resetMode {
                HStack(spacing: 0) {
                    TextField("验证码", text: $otpCode)
                        .font(.system(size: 16))
                        .keyboardType(.numberPad)
                        .padding(.horizontal, 18)
                        .frame(height: 54)

                    Rectangle()
                        .fill(Color.black.opacity(0.08))
                        .frame(width: 0.7, height: 22)

                    Button {
                        Task { await sendOtp() }
                    } label: {
                        Text(countdown > 0 ? "\(countdown)s" : "获取验证码")
                            .font(.system(size: 15, weight: .medium))
                            .foregroundStyle(countdown > 0 ? qTextSecondary : qBrandBlue)
                            .frame(width: 112, height: 54)
                            .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .disabled(busy || countdown > 0)
                }
            }

            if !modeOtp || resetMode {
                if resetMode {
                    Divider().padding(.leading, 18)
                }
                HStack(spacing: 8) {
                    Group {
                        if showPassword {
                            TextField(
                                resetMode ? "新密码（至少 6 位）" : (isRegister ? "设置密码（至少 6 位）" : "密码"),
                                text: $password
                            )
                        } else {
                            SecureField(
                                resetMode ? "新密码（至少 6 位）" : (isRegister ? "设置密码（至少 6 位）" : "密码"),
                                text: $password
                            )
                        }
                    }
                    .font(.system(size: 16))
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()

                    Button {
                        showPassword.toggle()
                    } label: {
                        Image(systemName: showPassword ? "eye.slash" : "eye")
                            .font(.system(size: 15))
                            .foregroundStyle(qTextSecondary)
                            .frame(width: 32, height: 32)
                    }
                    .buttonStyle(.plain)
                }
                .padding(.horizontal, 18)
                .frame(height: 54)
            }

            if totpRequired {
                Divider().padding(.leading, 18)
                HStack(spacing: 10) {
                    Image(systemName: "lock.shield.fill")
                        .font(.system(size: 15))
                        .foregroundStyle(qBrandBlue)
                    TextField("6 位动态验证码 / 恢复码 (XXXX-XXXX)", text: $totpCode)
                        .font(.system(size: 15.5, design: .monospaced))
                        .textInputAutocapitalization(.characters)
                        .autocorrectionDisabled()
                        .keyboardType(.asciiCapable)
                }
                .padding(.horizontal, 18)
                .frame(height: 54)
            }
        }
        .background(
            RoundedRectangle(cornerRadius: 16, style: .continuous)
                .fill(Color.white)
                .shadow(color: Color.black.opacity(0.035), radius: 10, y: 3)
        )

        if !isRegister {
            HStack {
                Button {
                    withAnimation(.spring(response: 0.25, dampingFraction: 0.85)) {
                        totpRequired.toggle()
                        if !totpRequired { totpCode = "" }
                    }
                } label: {
                    Label(
                        totpRequired ? "收起两步验证码" : "已开启两步验证？点击提前填写动态码",
                        systemImage: totpRequired ? "checkmark.shield.fill" : "shield"
                    )
                    .font(.caption.weight(.medium))
                    .foregroundStyle(qBrandBlue)
                }
                .buttonStyle(.plain)
                Spacer()
            }
            .padding(.horizontal, 6)
            .padding(.top, 8)
        }

        if totpRequired {
            Text("此账号已开启两步验证，请输入验证器 6 位动态码或 8 位一次性恢复码。")
                .font(.caption)
                .foregroundStyle(qBrandBlue)
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(.horizontal, 6)
                .padding(.top, 4)
                .transition(.opacity)
        }

        if let sentHint {
            Text(sentHint)
                .font(.caption)
                .foregroundStyle(Color(red: 0.08, green: 0.50, blue: 0.24))
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(.horizontal, 6)
                .padding(.top, 10)
                .transition(.opacity)
        }

        Button {
            Task { await submitAuth() }
        } label: {
            ZStack {
                RoundedRectangle(cornerRadius: 14, style: .continuous)
                    .fill(qBrandBlue)
                    .frame(height: 50)
                if busy {
                    ProgressView().tint(.white)
                } else {
                    Text(resetMode ? "确认重置" : (modeOtp ? "登录" : (isRegister ? "注册并登录" : "登录")))
                        .font(.system(size: 17, weight: .semibold))
                        .foregroundStyle(.white)
                }
            }
        }
        .buttonStyle(AppleSpringButtonStyle())
        .disabled(busy)
        .padding(.top, 20)

        if resetMode {
            Button("返回登录") {
                withAnimation(.spring(response: 0.28, dampingFraction: 0.85)) {
                    resetMode = false
                    sentHint = nil
                    totpRequired = false
                    totpCode = ""
                }
            }
            .font(.system(size: 15, weight: .medium))
            .foregroundStyle(qBrandBlue)
            .padding(.top, 20)
        } else {
            Button(modeOtp ? "使用密码登录" : "使用验证码登录") {
                withAnimation(.spring(response: 0.28, dampingFraction: 0.85)) {
                    modeOtp.toggle()
                    isRegister = false
                    sentHint = nil
                    totpRequired = false
                    totpCode = ""
                }
            }
            .font(.system(size: 15, weight: .medium))
            .foregroundStyle(qBrandBlue)
            .padding(.top, 20)

            if !modeOtp {
                HStack(spacing: 16) {
                    Button("忘记密码") {
                        withAnimation(.spring(response: 0.28, dampingFraction: 0.85)) {
                            resetMode = true
                            sentHint = nil
                            totpRequired = false
                            totpCode = ""
                        }
                    }
                    .font(.footnote)
                    .foregroundStyle(qTextSecondary)

                    Text("·").foregroundStyle(qTextSecondary.opacity(0.5))

                    Button(isRegister ? "已有账号" : "创建账号") {
                        withAnimation(.spring(response: 0.28, dampingFraction: 0.85)) {
                            isRegister.toggle()
                            totpRequired = false
                            totpCode = ""
                        }
                    }
                    .font(.footnote.weight(.medium))
                    .foregroundStyle(qBrandBlue)
                }
                .padding(.top, 12)
            }
        }
    }

    private func sendOtp() async {
        let id = identifier.trimmingCharacters(in: .whitespacesAndNewlines)
        if let err = validateEmailOnly(id) { onToast(err); return }
        busy = true
        defer { busy = false }
        do {
            let res = try await HubAccountClient.sendCode(hubHttp: hubHttp, identifier: id, channel: "email", purpose: resetMode ? "reset" : "login")
            countdown = 60
            withAnimation(.spring(response: 0.3, dampingFraction: 0.85)) {
                sentHint = "验证码已发送至邮箱 \(res.masked_target ?? id)"
            }
        } catch {
            onToast(error.localizedDescription)
        }
    }

    private func submitAuth() async {
        if !resetMode {
            guard agreed else { onToast("请先同意用户协议与隐私政策"); return }
        }
        let id = identifier.trimmingCharacters(in: .whitespacesAndNewlines)
        if resetMode || modeOtp || isRegister {
            if let err = validateEmailOnly(id) { onToast(err); return }
        } else {
            guard !id.isEmpty else { onToast("请输入邮箱或账号"); return }
        }
        let cleanTotp = totpCode.trimmingCharacters(in: .whitespacesAndNewlines)
        if totpRequired && cleanTotp.isEmpty {
            onToast("请输入 6 位动态验证码或 8 位恢复码")
            return
        }
        let totpParam: String? = totpRequired ? cleanTotp : nil
        busy = true
        defer { busy = false }
        do {
            if resetMode {
                guard otpCode.count == 6 else { onToast("请输入 6 位验证码"); return }
                guard password.count >= 6 else { onToast("新密码至少 6 位"); return }
                let (tok, usr) = try await HubAccountClient.resetPassword(
                    hubHttp: hubHttp,
                    identifier: id,
                    code: otpCode,
                    newPassword: password,
                    totpCode: totpParam
                )
                onLoggedIn(tok, usr)
            } else if modeOtp {
                guard otpCode.count == 6 else { onToast("请输入 6 位验证码"); return }
                let (tok, usr) = try await HubAccountClient.loginCode(
                    hubHttp: hubHttp,
                    identifier: id,
                    code: otpCode,
                    channel: "email",
                    totpCode: totpParam
                )
                onLoggedIn(tok, usr)
            } else {
                guard password.count >= 6 else { onToast("密码至少 6 位"); return }
                let (tok, usr) = isRegister
                    ? try await HubAccountClient.register(hubHttp: hubHttp, username: id, password: password, displayName: "")
                    : try await HubAccountClient.login(hubHttp: hubHttp, username: id, password: password, totpCode: totpParam)
                onLoggedIn(tok, usr)
            }
        } catch {
            let msg = error.localizedDescription
            if msg.contains("TOTP_REQUIRED") || msg.contains("动态验证码") || msg.contains("2FA") {
                withAnimation(.spring(response: 0.28, dampingFraction: 0.86)) {
                    totpRequired = true
                }
                let cleanMsg = msg.replacingOccurrences(of: "TOTP_REQUIRED:", with: "").trimmingCharacters(in: .whitespacesAndNewlines)
                onToast(cleanMsg.isEmpty ? "请输入 6 位动态验证码或恢复码" : cleanMsg)
            } else {
                onToast(msg)
            }
        }
    }
}

// MARK: - Unified Swipe-to-Delete Container (ScrollView / LazyVGrid safe, zero tap-through)
private struct IOSSwipeToDeleteCard<Content: View>: View {
    let itemId: String
    @Binding var openItemId: String?
    let enabled: Bool
    var cornerRadius: CGFloat = 16
    var onTap: (() -> Void)? = nil
    let onDelete: () -> Void
    @ViewBuilder let content: () -> Content

    private let actionWidth: CGFloat = 82

    @GestureState private var dragActive = false
    @State private var offset: CGFloat = 0
    @State private var baseOffset: CGFloat = 0
    @State private var cardWidth: CGFloat = 320
    @State private var horizontalLock: Bool? = nil
    @State private var fullSwipeHapticFired = false
    @State private var lastSwipeEndedAt: CFAbsoluteTime = 0

    private var fullSwipeThreshold: CGFloat {
        max(actionWidth + 44, cardWidth * 0.55)
    }

    private var isSwipeActiveOrOpen: Bool {
        dragActive || horizontalLock == true || offset < -2 || baseOffset < 0
    }

    private func snapClosed() {
        withAnimation(.spring(response: 0.28, dampingFraction: 0.86)) {
            offset = 0
            baseOffset = 0
        }
        if openItemId == itemId {
            openItemId = nil
        }
    }

    private func snapOpen() {
        openItemId = itemId
        withAnimation(.spring(response: 0.28, dampingFraction: 0.84)) {
            offset = -actionWidth
            baseOffset = -actionWidth
        }
    }

    private func handleCardTap() {
        // 1. If this or any other card is currently swiped open, tapping only closes it — never navigates!
        if openItemId != nil || abs(offset) > 2 || baseOffset < 0 {
            snapClosed()
            openItemId = nil
            return
        }
        // 2. Ignore taps during or immediately after a horizontal drag to guarantee zero swipe-to-open misfires.
        if dragActive || horizontalLock == true || (CFAbsoluteTimeGetCurrent() - lastSwipeEndedAt) < 0.35 {
            return
        }
        onTap?()
    }

    var body: some View {
        if enabled {
            ZStack(alignment: .trailing) {
                if offset < -1 || baseOffset < 0 {
                    HStack(spacing: 0) {
                        Spacer(minLength: 0)
                        Button {
                            guard horizontalLock != true else { return }
                            lastSwipeEndedAt = CFAbsoluteTimeGetCurrent()
                            UIImpactFeedbackGenerator(style: .medium).impactOccurred()
                            snapClosed()
                            onDelete()
                        } label: {
                            VStack(spacing: 4) {
                                Image(systemName: "trash.fill")
                                    .font(.system(size: 16, weight: .semibold))
                                Text("删除")
                                    .font(.system(size: 11.5, weight: .semibold))
                            }
                            .foregroundStyle(.white)
                            .frame(width: max(actionWidth, -offset - 6))
                            .frame(maxHeight: .infinity)
                            .background(Color.red, in: RoundedRectangle(cornerRadius: cornerRadius, style: .continuous))
                        }
                        .buttonStyle(.plain)
                        .allowsHitTesting(offset <= -actionWidth * 0.5 && horizontalLock != true)
                    }
                    .padding(.leading, 8)
                }

                content()
                    .contentShape(Rectangle())
                    .allowsHitTesting(!isSwipeActiveOrOpen && openItemId == nil)
                    .onTapGesture {
                        handleCardTap()
                    }
                    .overlay {
                        // Intercept taps anywhere on the foreground card while swiped open or another card is open
                        // so inner buttons / labels never fire accidental navigation when closing a swipe row.
                        if isSwipeActiveOrOpen || openItemId != nil {
                            Color.clear
                                .contentShape(Rectangle())
                                .onTapGesture {
                                    handleCardTap()
                                }
                        }
                    }
                    .offset(x: offset)
            }
            .background(
                GeometryReader { g in
                    Color.clear
                        .onAppear { cardWidth = max(120, g.size.width) }
                        .onChange(of: g.size.width) { newW in cardWidth = max(120, newW) }
                }
            )
            .clipShape(RoundedRectangle(cornerRadius: cornerRadius, style: .continuous))
            .shadow(color: Color.black.opacity(0.04), radius: 8, y: 2)
            .simultaneousGesture(
                DragGesture(minimumDistance: 10, coordinateSpace: .global)
                    .updating($dragActive) { _, state, _ in
                        state = true
                    }
                    .onChanged { val in
                        let dx = val.translation.width
                        let dy = val.translation.height
                        if horizontalLock == nil {
                            if max(abs(dx), abs(dy)) < 10 { return }
                            let isHoriz = abs(dx) > abs(dy) * 1.25
                            horizontalLock = isHoriz
                            if isHoriz {
                                // Only start horizontal swipe when swiping left, or swiping right to close an open row.
                                if baseOffset == 0 && dx > 0 {
                                    horizontalLock = false
                                    return
                                }
                                if openItemId != nil && openItemId != itemId {
                                    openItemId = nil
                                }
                            } else if openItemId != nil {
                                // Vertical scrolling automatically closes any open swipe row.
                                openItemId = nil
                                if baseOffset < 0 {
                                    snapClosed()
                                }
                            }
                        }
                        guard horizontalLock == true else { return }
                        let raw = baseOffset + dx
                        let maxLeft = -min(cardWidth * 0.78, fullSwipeThreshold + 56)
                        let clamped: CGFloat
                        if raw > 0 {
                            clamped = 0
                        } else if raw < -actionWidth {
                            let extra = (-raw) - actionWidth
                            clamped = max(maxLeft, -(actionWidth + extra * 0.85))
                        } else {
                            clamped = raw
                        }
                        offset = clamped
                        let pastFull = (-clamped) >= fullSwipeThreshold
                        if pastFull && !fullSwipeHapticFired {
                            fullSwipeHapticFired = true
                            UIImpactFeedbackGenerator(style: .medium).impactOccurred()
                        } else if !pastFull && fullSwipeHapticFired {
                            fullSwipeHapticFired = false
                        }
                    }
                    .onEnded { val in
                        let wasHorizontal = (horizontalLock == true)
                        let triggeredHaptic = fullSwipeHapticFired
                        horizontalLock = nil
                        fullSwipeHapticFired = false
                        guard wasHorizontal else { return }
                        lastSwipeEndedAt = CFAbsoluteTimeGetCurrent()
                        let current = offset
                        let predicted = baseOffset + val.predictedEndTranslation.width
                        if (-current) >= fullSwipeThreshold {
                            if !triggeredHaptic {
                                UIImpactFeedbackGenerator(style: .medium).impactOccurred()
                            }
                            snapClosed()
                            onDelete()
                        } else if current < -actionWidth * 0.45 || (val.translation.width < -24 && predicted < -actionWidth) {
                            snapOpen()
                        } else {
                            snapClosed()
                        }
                    }
            )
            .onChange(of: dragActive) { active in
                if !active && horizontalLock != nil {
                    let wasHorizontal = (horizontalLock == true)
                    horizontalLock = nil
                    fullSwipeHapticFired = false
                    if wasHorizontal {
                        lastSwipeEndedAt = CFAbsoluteTimeGetCurrent()
                    }
                    if offset < -actionWidth * 0.45 {
                        snapOpen()
                    } else {
                        snapClosed()
                    }
                }
            }
            .onChange(of: openItemId) { newOpen in
                if newOpen != itemId && (offset != 0 || baseOffset != 0) && !dragActive {
                    snapClosed()
                }
            }
            .contextMenu {
                Button(role: .destructive) {
                    snapClosed()
                    onDelete()
                } label: {
                    Label("移除设备", systemImage: "trash")
                }
            }
        } else {
            content()
                .contentShape(Rectangle())
                .onTapGesture {
                    if openItemId != nil {
                        openItemId = nil
                    } else {
                        onTap?()
                    }
                }
        }
    }
}

// MARK: - Local Network Denied Banner (Apple TN3179)
private struct IOSLocalNetworkDeniedBanner: View {
    @ObservedObject var permissionsManager: SystemPermissionsManager

    var body: some View {
        if permissionsManager.localNetworkStatus == .denied {
            VStack(alignment: .leading, spacing: 10) {
                HStack(alignment: .top, spacing: 10) {
                    Image(systemName: "wifi.exclamationmark")
                        .font(.system(size: 16, weight: .semibold))
                        .foregroundStyle(Color(red: 0.85, green: 0.34, blue: 0.12))
                        .frame(width: 32, height: 32)
                        .background(Color(red: 0.95, green: 0.45, blue: 0.16).opacity(0.14), in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                    VStack(alignment: .leading, spacing: 3) {
                        Text("本地网络权限未开启")
                            .font(.subheadline.weight(.semibold))
                            .foregroundStyle(qTextPrimary)
                        Text("局域网设备发现与低延迟局域网直连已受限，连接将自动回退公网中转。")
                            .font(.caption)
                            .foregroundStyle(qTextSecondary)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                    Spacer(minLength: 4)
                }

                HStack(spacing: 8) {
                    Button {
                        SystemPermissionsManager.openAppSettings()
                    } label: {
                        Label("前往系统设置", systemImage: "gearshape.fill")
                            .font(.caption.weight(.semibold))
                            .foregroundStyle(.white)
                            .padding(.horizontal, 12)
                            .padding(.vertical, 7)
                            .background(qBrandBlue, in: Capsule())
                    }
                    .buttonStyle(AppleSpringButtonStyle())

                    Button {
                        permissionsManager.probeLocalNetwork(force: true)
                    } label: {
                        Text(permissionsManager.isProbingLocalNetwork ? "检测中..." : "重新检测")
                            .font(.caption.weight(.medium))
                            .foregroundStyle(qTextSecondary)
                            .padding(.horizontal, 12)
                            .padding(.vertical, 7)
                            .background(Color.black.opacity(0.06), in: Capsule())
                    }
                    .buttonStyle(.plain)
                    .disabled(permissionsManager.isProbingLocalNetwork)

                    Spacer()
                }
            }
            .padding(14)
            .background(
                RoundedRectangle(cornerRadius: 18, style: .continuous)
                    .fill(Color.white)
                    .overlay(
                        RoundedRectangle(cornerRadius: 18, style: .continuous)
                            .strokeBorder(Color(red: 0.95, green: 0.45, blue: 0.16).opacity(0.28), lineWidth: 1)
                    )
                    .shadow(color: Color.black.opacity(0.03), radius: 8, y: 2)
            )
        }
    }
}

// MARK: - 2. Controllable Devices Tab (matches Screenshot 3!)
private struct IOSControllableDevicesTab: View {
    let devices: [AccountDevice]
    let localDeviceId: String
    let hasLoadedOnce: Bool
    let refreshing: Bool
    var nudgingDeviceId: String? = nil
    @ObservedObject var permissionsManager: SystemPermissionsManager
    var resumeSession: IOSLastActiveSession? = nil
    var onDismissResume: (() -> Void)? = nil
    let onRefresh: () async -> Void
    let onSelect: (AccountDevice) -> Void
    var onQuickConnect: ((AccountDevice) -> Void)? = nil
    var onNudge: ((AccountDevice) -> Void)? = nil
    var onDelete: ((AccountDevice) -> Void)? = nil
    let onScanQr: () -> Void

    @State private var onlineExpanded = true
    @State private var offlineExpanded = false
    @State private var showAll = false
    @State private var pendingDeleteDevice: AccountDevice? = nil
    @State private var openSwipeDeviceId: String? = nil

    private var visibleDevices: [AccountDevice] {
        showAll ? devices : devices.filter { $0.device_id != localDeviceId }
    }
    private func isEffectivelyOnline(_ dev: AccountDevice) -> Bool {
        dev.online || dev.device_id == localDeviceId
    }
    private var onlineList: [AccountDevice] { visibleDevices.filter { isEffectivelyOnline($0) } }
    private var offlineList: [AccountDevice] { visibleDevices.filter { !isEffectivelyOnline($0) } }

    var body: some View {
        GeometryReader { geo in
            let w = geo.size.width
            let isLandscape = geo.size.width > geo.size.height
            let isPad = QlinkOrientationManager.isPad
            let colCount = (isLandscape && w >= 1020) ? 3 : (w >= 640 ? 2 : 1)
            let hPad: CGFloat = isLandscape && w >= 900 ? 32 : (w >= 640 ? 24 : 18)
            let maxContentW: CGFloat = isLandscape && w >= 1020 ? 1240 : (w >= 640 ? 940 : .infinity)
            let gridColumns = Array(repeating: GridItem(.flexible(), spacing: 14), count: colCount)
            let heroDesktop = isPad ? onlineList.first(where: { $0.isDesktop && $0.remoteControlAvailable && $0.device_id != localDeviceId }) : nil
            let remainingOnline = heroDesktop != nil ? onlineList.filter { $0.device_id != heroDesktop!.device_id } : onlineList

            VStack(spacing: 0) {
                HStack(spacing: 10) {
                    Text("可控设备")
                        .font(.system(size: w >= 640 ? 30 : 28, weight: .bold))
                        .foregroundStyle(qTextPrimary)
                    Spacer()
                    AdaptiveGlassContainer(spacing: 8) {
                        HStack(spacing: 8) {
                            Button {
                                showAll.toggle()
                            } label: {
                                Label(showAll ? "仅远端" : "全部设备", systemImage: "laptopcomputer.and.iphone")
                                    .font(.footnote.weight(.medium))
                                    .foregroundStyle(qTextPrimary)
                                    .padding(.horizontal, 12)
                                    .padding(.vertical, 7)
                                    .liquidGlassCapsule()
                            }
                            .buttonStyle(.plain)

                            Button(action: onScanQr) {
                                Image(systemName: "qrcode.viewfinder")
                                    .font(.system(size: 14, weight: .semibold))
                                    .foregroundStyle(qTextPrimary)
                                    .frame(width: 34, height: 34)
                                    .liquidGlassCircle()
                            }
                            .buttonStyle(.plain)
                        }
                    }
                }
                .frame(maxWidth: maxContentW, alignment: .leading)
                .padding(.horizontal, hPad)
                .padding(.top, 8)
                .padding(.bottom, 10)
                .frame(maxWidth: .infinity)
                .background(qBgCanvas)
                .zIndex(2)

                ScrollView(showsIndicators: false) {
                    VStack(alignment: .leading, spacing: 14) {
                    IOSLocalNetworkDeniedBanner(permissionsManager: permissionsManager)

                    // Cold-start 15-minute instant resume capsule (Phase 3 C7)
                    if let resume = resumeSession,
                       let resumeTarget = devices.first(where: { $0.device_id == resume.deviceId }) {
                        let resumeName = resume.deviceName.isEmpty ? resumeTarget.displayLabel : resume.deviceName
                        HStack(spacing: 10) {
                            Button {
                                UIImpactFeedbackGenerator(style: .light).impactOccurred()
                                if let onQuickConnect {
                                    onQuickConnect(resumeTarget)
                                } else {
                                    onSelect(resumeTarget)
                                }
                            } label: {
                                HStack(spacing: 8) {
                                    OnlinePulseDot(online: isEffectivelyOnline(resumeTarget), size: 7)
                                    Text("继续连接 \(resumeName)")
                                        .font(.system(size: 13.5, weight: .semibold))
                                        .foregroundStyle(.white)
                                        .lineLimit(1)
                                    Image(systemName: "arrow.right")
                                        .font(.system(size: 11.5, weight: .bold))
                                        .foregroundStyle(Color.white.opacity(0.82))
                                }
                                .padding(.vertical, 9)
                                .padding(.leading, 14)
                                .padding(.trailing, 6)
                                .contentShape(Capsule())
                            }
                            .buttonStyle(.plain)

                            if let onDismissResume {
                                Button(action: onDismissResume) {
                                    Image(systemName: "xmark")
                                        .font(.system(size: 10, weight: .bold))
                                        .foregroundStyle(Color.white.opacity(0.75))
                                        .frame(width: 24, height: 24)
                                        .background(Color.white.opacity(0.14), in: Circle())
                                }
                                .buttonStyle(.plain)
                                .padding(.trailing, 8)
                                .accessibilityLabel("关闭继续连接提示")
                            }
                        }
                        .darkLiquidGlass(in: Capsule(), interactive: true)
                        .shadow(color: Color.black.opacity(0.14), radius: 10, y: 4)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .transition(.move(edge: .top).combined(with: .opacity))
                    }

                    if !hasLoadedOnce && visibleDevices.isEmpty {
                        if colCount > 1 {
                            LazyVGrid(columns: gridColumns, spacing: 14) {
                                ForEach(0..<(colCount * 2), id: \.self) { _ in
                                    DeviceCardSkeletonView()
                                }
                            }
                        } else {
                            VStack(spacing: 12) {
                                DeviceCardSkeletonView()
                                DeviceCardSkeletonView()
                            }
                        }
                    } else if visibleDevices.isEmpty && !refreshing {
                        VStack(spacing: 12) {
                            Image(systemName: "desktopcomputer")
                                .font(.system(size: 38))
                                .foregroundStyle(qBrandBlue)
                            Text("暂无设备")
                                .font(.headline)
                                .foregroundStyle(qTextPrimary)
                            Button(action: onScanQr) {
                                Label("扫码登录电脑", systemImage: "qrcode.viewfinder")
                                    .font(.subheadline.weight(.semibold))
                                    .foregroundStyle(.white)
                                    .padding(.horizontal, 20)
                                    .padding(.vertical, 10)
                                    .background(qBrandBlue, in: Capsule())
                            }
                            .buttonStyle(AppleSpringButtonStyle())
                        }
                        .frame(maxWidth: w >= 640 ? 460 : .infinity)
                        .padding(26)
                        .background(Color.white, in: RoundedRectangle(cornerRadius: 20, style: .continuous))
                        .frame(maxWidth: .infinity)
                    } else {
                        sectionHeader("在线设备 \(onlineList.count)", expanded: $onlineExpanded)
                        if onlineExpanded {
                            // Native iPad Hero Spotlight Card for primary online desktop host (1-tap Enter Desktop)
                            if let hero = heroDesktop {
                                let busyHero = hero.isControlledByOther(localDeviceId: localDeviceId)
                                IOSSwipeToDeleteCard(
                                    itemId: hero.device_id,
                                    openItemId: $openSwipeDeviceId,
                                    enabled: hero.device_id != localDeviceId && onDelete != nil,
                                    cornerRadius: 20,
                                    onTap: { onSelect(hero) },
                                    onDelete: { pendingDeleteDevice = hero }
                                ) {
                                    HStack(spacing: 0) {
                                        ZStack(alignment: .topLeading) {
                                            DeviceRealWallpaperView(
                                                wallpaperB64: hero.wallpaper_b64,
                                                isDesktop: true,
                                                online: true
                                            )
                                            HStack(spacing: 5) {
                                                if busyHero {
                                                    Circle().fill(Color.orange).frame(width: 6, height: 6)
                                                    Text("被控中").font(.system(size: 11, weight: .semibold)).foregroundStyle(.white)
                                                } else {
                                                    OnlinePulseDot(online: true, size: 6)
                                                    Text("在线").font(.system(size: 11, weight: .medium)).foregroundStyle(.white)
                                                }
                                            }
                                            .padding(.horizontal, 10)
                                            .padding(.vertical, 4)
                                            .background(Color.black.opacity(0.62), in: Capsule())
                                            .padding(12)
                                        }
                                        .frame(width: isLandscape ? 320 : 240, height: isLandscape ? 168 : 150)
                                        .clipShape(SelectiveCornerShape(corners: [.topLeft, .bottomLeft], radius: 20))

                                        VStack(alignment: .leading, spacing: 8) {
                                            HStack(spacing: 8) {
                                                Text(hero.displayLabel)
                                                    .font(.system(size: 20, weight: .bold))
                                                    .foregroundStyle(qTextPrimary)
                                                    .lineLimit(1)
                                                Spacer()
                                                Text("ID \(hero.formattedShortId)")
                                                    .font(.system(size: 12, weight: .medium, design: .monospaced))
                                                    .foregroundStyle(qTextSecondary)
                                            }
                                            if let hw = hero.hardware {
                                                let specSummary = [hw.cpu, hw.gpu, hw.screen]
                                                    .compactMap { $0?.trimmingCharacters(in: .whitespacesAndNewlines) }
                                                    .filter { !$0.isEmpty }
                                                    .prefix(2)
                                                    .joined(separator: " · ")
                                                if !specSummary.isEmpty {
                                                    Text(specSummary)
                                                        .font(.system(size: 12.5))
                                                        .foregroundStyle(qTextSecondary)
                                                        .lineLimit(1)
                                                }
                                            }
                                            Spacer(minLength: 4)
                                            HStack(spacing: 10) {
                                                if busyHero, let onNudge {
                                                    Button { onNudge(hero) } label: {
                                                        Label(nudgingDeviceId == hero.device_id ? "已提醒" : "提醒对方", systemImage: "bell.badge.fill")
                                                            .font(.subheadline.weight(.semibold))
                                                            .foregroundStyle(.white)
                                                            .padding(.horizontal, 16)
                                                            .padding(.vertical, 9)
                                                            .background(Color.orange, in: Capsule())
                                                    }
                                                    .buttonStyle(AppleSpringButtonStyle())
                                                } else {
                                                    Button {
                                                        if let onQuickConnect {
                                                            onQuickConnect(hero)
                                                        } else {
                                                            onSelect(hero)
                                                        }
                                                    } label: {
                                                        Label("进入桌面", systemImage: "display")
                                                            .font(.subheadline.weight(.semibold))
                                                            .foregroundStyle(.white)
                                                            .padding(.horizontal, 18)
                                                            .padding(.vertical, 9)
                                                            .background(qBrandBlue, in: Capsule())
                                                    }
                                                    .buttonStyle(AppleSpringButtonStyle())
                                                }
                                                Button { onSelect(hero) } label: {
                                                    Text("设备详情")
                                                        .font(.subheadline.weight(.medium))
                                                        .foregroundStyle(qTextPrimary)
                                                        .padding(.horizontal, 14)
                                                        .padding(.vertical, 9)
                                                        .background(qBgCanvas, in: Capsule())
                                                }
                                                .buttonStyle(AppleSpringButtonStyle())
                                            }
                                        }
                                        .padding(18)
                                        .frame(maxWidth: .infinity, alignment: .leading)
                                    }
                                    .frame(height: isLandscape ? 168 : 150)
                                    .background(
                                        RoundedRectangle(cornerRadius: 20, style: .continuous)
                                            .fill(Color.white)
                                            .shadow(color: Color.black.opacity(0.045), radius: 12, y: 3)
                                    )
                                }
                            }
                            if !remainingOnline.isEmpty {
                                if colCount > 1 {
                                    LazyVGrid(columns: gridColumns, spacing: 14) {
                                        ForEach(remainingOnline) { dev in
                                            let isSelfDev = dev.device_id == localDeviceId
                                            IOSSwipeToDeleteCard(
                                                itemId: dev.device_id,
                                                openItemId: $openSwipeDeviceId,
                                                enabled: !isSelfDev && onDelete != nil,
                                                cornerRadius: 16,
                                                onTap: { onSelect(dev) },
                                                onDelete: { pendingDeleteDevice = dev }
                                            ) {
                                                IOSDeviceCard(
                                                    device: dev,
                                                    isSelf: isSelfDev,
                                                    localDeviceId: localDeviceId,
                                                    isNudging: nudgingDeviceId == dev.device_id,
                                                    onNudge: onNudge.map { fn in { fn(dev) } },
                                                    embedInSwipeCard: true
                                                ) { onSelect(dev) }
                                            }
                                        }
                                    }
                                } else {
                                    ForEach(remainingOnline) { dev in
                                        let isSelfDev = dev.device_id == localDeviceId
                                        IOSSwipeToDeleteCard(
                                            itemId: dev.device_id,
                                            openItemId: $openSwipeDeviceId,
                                            enabled: !isSelfDev && onDelete != nil,
                                            cornerRadius: 16,
                                            onTap: { onSelect(dev) },
                                            onDelete: { pendingDeleteDevice = dev }
                                        ) {
                                            IOSDeviceCard(
                                                device: dev,
                                                isSelf: isSelfDev,
                                                localDeviceId: localDeviceId,
                                                isNudging: nudgingDeviceId == dev.device_id,
                                                onNudge: onNudge.map { fn in { fn(dev) } },
                                                embedInSwipeCard: true
                                            ) { onSelect(dev) }
                                        }
                                    }
                                }
                            }
                        }

                        if !offlineList.isEmpty {
                            sectionHeader("离线设备 \(offlineList.count)", expanded: $offlineExpanded)
                                .padding(.top, 6)
                            if offlineExpanded {
                                if colCount > 1 {
                                    LazyVGrid(columns: gridColumns, spacing: 14) {
                                        ForEach(offlineList) { dev in
                                            let isSelfDev = dev.device_id == localDeviceId
                                            IOSSwipeToDeleteCard(
                                                itemId: dev.device_id,
                                                openItemId: $openSwipeDeviceId,
                                                enabled: !isSelfDev && onDelete != nil,
                                                cornerRadius: 16,
                                                onTap: { onSelect(dev) },
                                                onDelete: { pendingDeleteDevice = dev }
                                            ) {
                                                IOSDeviceCard(
                                                    device: dev,
                                                    isSelf: isSelfDev,
                                                    localDeviceId: localDeviceId,
                                                    embedInSwipeCard: true
                                                ) { onSelect(dev) }
                                            }
                                        }
                                    }
                                } else {
                                    ForEach(offlineList) { dev in
                                        let isSelfDev = dev.device_id == localDeviceId
                                        IOSSwipeToDeleteCard(
                                            itemId: dev.device_id,
                                            openItemId: $openSwipeDeviceId,
                                            enabled: !isSelfDev && onDelete != nil,
                                            cornerRadius: 16,
                                            onTap: { onSelect(dev) },
                                            onDelete: { pendingDeleteDevice = dev }
                                        ) {
                                            IOSDeviceCard(
                                                device: dev,
                                                isSelf: isSelfDev,
                                                localDeviceId: localDeviceId,
                                                embedInSwipeCard: true
                                            ) { onSelect(dev) }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                .frame(maxWidth: maxContentW, alignment: .leading)
                .padding(.horizontal, hPad)
                .padding(.top, 6)
                .padding(.bottom, 24)
                .frame(maxWidth: .infinity)
            }
            .clipped()
            .refreshable { await onRefresh() }
            }
        }
        .alert(
            "确认移除设备",
            isPresented: Binding(
                get: { pendingDeleteDevice != nil },
                set: { if !$0 { pendingDeleteDevice = nil } }
            ),
            presenting: pendingDeleteDevice
        ) { dev in
            Button("取消", role: .cancel) { pendingDeleteDevice = nil }
            Button("移除设备", role: .destructive) {
                let target = dev
                pendingDeleteDevice = nil
                onDelete?(target)
            }
        } message: { dev in
            Text("确定将「\(dev.displayLabel)」从账号中移除吗？移除后如需控制需重新登录绑定。")
        }
    }

    private func sectionHeader(_ title: String, expanded: Binding<Bool>) -> some View {
        let isOffline = title.hasPrefix("离线")
        return Button {
            UISelectionFeedbackGenerator().selectionChanged()
            withAnimation(.spring(response: 0.28, dampingFraction: 0.85)) {
                expanded.wrappedValue.toggle()
            }
        } label: {
            HStack(spacing: 8) {
                Circle()
                    .fill(isOffline ? Color(red: 0.64, green: 0.67, blue: 0.72) : Color(red: 0.18, green: 0.78, blue: 0.42))
                    .frame(width: 7, height: 7)
                Text(title)
                    .font(.subheadline.weight(.semibold))
                    .foregroundStyle(isOffline ? qTextSecondary : qTextPrimary)
                Spacer(minLength: 8)
                HStack(spacing: 4) {
                    Text(expanded.wrappedValue ? "收起" : "展开")
                        .font(.caption.weight(.medium))
                        .foregroundStyle(qTextSecondary)
                    Image(systemName: "chevron.right")
                        .font(.caption.weight(.semibold))
                        .foregroundStyle(qTextSecondary)
                        .rotationEffect(.degrees(expanded.wrappedValue ? 90 : 0))
                }
                .padding(.horizontal, 10)
                .padding(.vertical, 5)
                .background(Color.black.opacity(0.045), in: Capsule())
            }
            .padding(.horizontal, 4)
            .frame(maxWidth: .infinity, minHeight: 44, alignment: .leading)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
    }
}

private extension AccountDevice {
    /// Account presence and the ability to accept a remote-control session are distinct.
    /// Old API versions omitted host_online; only desktop presence had that meaning.
    var remoteControlBlockReason: String? {
        if !online { return "设备当前离线" }
        if allow_control == false { return "设备未开启远程控制" }
        if host_online == false || (host_online == nil && !isDesktop) {
            return "设备在线，远控服务未就绪"
        }
        return nil
    }

    var remoteControlAvailable: Bool { remoteControlBlockReason == nil }

    var isMacDevice: Bool {
        let os = os_name.lowercased()
        let name = displayLabel.lowercased()
        let host = hostname.lowercased()
        return os.contains("mac") || os.contains("darwin") || os.contains("osx")
            || name.contains("macbook") || name.contains("imac") || name.contains("mac mini")
            || name.contains("mac studio") || name.contains("mac pro")
            || host.contains("macbook") || host.contains("imac")
    }

    var isLinuxDevice: Bool {
        let os = os_name.lowercased()
        return os.contains("linux") || os.contains("ubuntu") || os.contains("debian") || os.contains("arch")
    }

    var isIPadDevice: Bool {
        let os = os_name.lowercased()
        let name = displayLabel.lowercased()
        let host = hostname.lowercased()
        return os.contains("ipad") || name.contains("ipad") || host.contains("ipad")
    }

    var platformIconName: String {
        if isMacDevice { return "laptopcomputer" }
        if isLinuxDevice { return "terminal.fill" }
        if isDesktop { return "square.grid.2x2.fill" }
        if isIPadDevice { return "ipad" }
        return "iphone"
    }
}

private struct IOSDeviceCard: View {
    let device: AccountDevice
    let isSelf: Bool
    var localDeviceId: String = ""
    var isNudging: Bool = false
    var onNudge: (() -> Void)? = nil
    var embedInSwipeCard: Bool = false
    let onTap: () -> Void

    private var effectiveOnline: Bool {
        device.online || isSelf
    }

    private var busyByOther: Bool {
        !isSelf && device.isControlledByOther(localDeviceId: localDeviceId)
    }

    var body: some View {
        if embedInSwipeCard {
            cardContent
        } else {
            Button(action: onTap) {
                cardContent
            }
            .buttonStyle(AppleSpringButtonStyle())
        }
    }

    private var cardContent: some View {
        HStack(spacing: 0) {
                ZStack(alignment: .topLeading) {
                    DeviceRealWallpaperView(
                        wallpaperB64: device.wallpaper_b64,
                        isDesktop: device.isDesktop,
                        online: effectiveOnline
                    )
                    if busyByOther {
                        HStack(spacing: 5) {
                            Circle()
                                .fill(Color.orange)
                                .frame(width: 6, height: 6)
                            Text("被控中")
                                .font(.system(size: 11, weight: .semibold))
                                .foregroundStyle(.white)
                        }
                        .padding(.horizontal, 8)
                        .padding(.vertical, 3)
                        .background(Color.black.opacity(0.68), in: Capsule())
                        .padding(8)
                    } else if effectiveOnline {
                        HStack(spacing: 5) {
                            OnlinePulseDot(online: true, size: 6)
                            Text("在线")
                                .font(.system(size: 11, weight: .medium))
                                .foregroundStyle(.white)
                        }
                        .padding(.horizontal, 8)
                        .padding(.vertical, 3)
                        .background(Color.black.opacity(0.62), in: Capsule())
                        .padding(8)
                    }
                }
                .frame(width: 136, height: 92)
                .clipShape(SelectiveCornerShape(corners: [.topLeft, .bottomLeft], radius: 16))

                HStack {
                    VStack(alignment: .leading, spacing: 7) {
                        HStack(spacing: 6) {
                            Text(device.displayLabel)
                                .font(.system(size: 16, weight: .semibold))
                                .foregroundStyle(effectiveOnline ? qTextPrimary : qTextSecondary)
                                .lineLimit(1)
                            if isSelf {
                                Text("本机")
                                    .font(.system(size: 10, weight: .semibold))
                                    .foregroundStyle(qBrandBlue)
                                    .padding(.horizontal, 6)
                                    .padding(.vertical, 2)
                                    .background(qBrandBlueSoft, in: RoundedRectangle(cornerRadius: 5))
                            }
                        }
                        if busyByOther {
                            Text("正被 \(device.controllerDisplayName) 控制")
                                .font(.system(size: 11.5, weight: .medium))
                                .foregroundStyle(Color.orange)
                                .lineLimit(1)
                        } else {
                            HStack(spacing: 6) {
                                Image(systemName: device.platformIconName)
                                    .font(.system(size: 11, weight: .medium))
                                    .foregroundStyle(.white)
                                    .frame(width: 22, height: 22)
                                    .background(
                                        effectiveOnline
                                            ? (device.isMacDevice ? Color(red: 0.18, green: 0.20, blue: 0.24) : qBrandBlue)
                                            : Color(red: 0.72, green: 0.75, blue: 0.80),
                                        in: RoundedRectangle(cornerRadius: 6, style: .continuous)
                                    )
                                if let sid = device.short_id, !sid.isEmpty {
                                    Text(device.formattedShortId)
                                        .font(.system(size: 12, design: .monospaced))
                                        .foregroundStyle(qTextSecondary)
                                }
                            }
                        }
                    }
                    Spacer()
                    if busyByOther, device.remoteControlAvailable, let onNudge {
                        Button(action: onNudge) {
                            HStack(spacing: 3) {
                                Image(systemName: "bell.badge.fill")
                                    .font(.system(size: 10.5, weight: .semibold))
                                Text(isNudging ? "已提醒" : "提醒")
                                    .font(.system(size: 11.5, weight: .semibold))
                            }
                            .foregroundStyle(.white)
                            .padding(.horizontal, 10)
                            .padding(.vertical, 6)
                            .background(Color.orange.opacity(isNudging ? 0.55 : 0.94), in: Capsule())
                        }
                        .buttonStyle(.plain)
                        .disabled(isNudging)
                    } else {
                        Image(systemName: "chevron.right")
                            .font(.system(size: 13, weight: .semibold))
                            .foregroundStyle(Color(red: 0.74, green: 0.77, blue: 0.82))
                    }
                }
                .padding(.horizontal, 14)
            }
            .frame(height: 92)
            .background(
                RoundedRectangle(cornerRadius: 16, style: .continuous)
                    .fill(Color.white)
                    .shadow(color: Color.black.opacity(0.04), radius: 8, y: 2)
            )
    }
}

// MARK: - Persistent Recent Connections & Quick Launch Desktop Apps Stores (Req 4, 5, 11)
private struct IOSRecentConnection: Codable, Identifiable, Equatable {
    let deviceId: String
    var alias: String
    var assistCode: String?
    var lastConnectedMs: Int64
    var id: String { deviceId }
}

private enum IOSRecentConnectionStore {
    private static let key = "qlink_ios_recent_assist_v1"

    static func load() -> [IOSRecentConnection] {
        guard let data = UserDefaults.standard.data(forKey: key),
              let arr = try? JSONDecoder().decode([IOSRecentConnection].self, from: data) else { return [] }
        return arr
    }

    static func save(_ items: [IOSRecentConnection]) {
        if let data = try? JSONEncoder().encode(Array(items.prefix(20))) {
            UserDefaults.standard.set(data, forKey: key)
        }
    }

    static func record(deviceId: String, alias: String, assistCode: String?) {
        var list = load().filter { $0.deviceId != deviceId }
        list.insert(
            IOSRecentConnection(
                deviceId: deviceId,
                alias: alias.isEmpty ? deviceId : alias,
                assistCode: (assistCode?.isEmpty == false) ? assistCode : nil,
                lastConnectedMs: Int64(Date().timeIntervalSince1970 * 1000)
            ),
            at: 0
        )
        save(list)
    }

    static func remove(deviceId: String) {
        save(load().filter { $0.deviceId != deviceId })
    }
}

private enum IOSQuickDesktopAppsStore {
    static let fallbackCatalog: [InstalledDesktopApp] = [
        InstalledDesktopApp(name: "Everything", target: "Everything.exe", icon: nil),
        InstalledDesktopApp(name: "Firefox", target: "firefox.exe", icon: nil),
        InstalledDesktopApp(name: "Google Chrome", target: "chrome.exe", icon: nil),
        InstalledDesktopApp(name: "Microsoft Edge", target: "msedge.exe", icon: nil),
        InstalledDesktopApp(name: "OBS Studio", target: "obs64.exe", icon: nil),
        InstalledDesktopApp(name: "Tailscale", target: "tailscale-ipn.exe", icon: nil),
        InstalledDesktopApp(name: "Visual Studio Code", target: "code.exe", icon: nil),
        InstalledDesktopApp(name: "WPS PDF", target: "wpspdf.exe", icon: nil),
        InstalledDesktopApp(name: "WPS文字", target: "wps.exe", icon: nil),
        InstalledDesktopApp(name: "WPS演示", target: "wpp.exe", icon: nil),
        InstalledDesktopApp(name: "WPS表格", target: "et.exe", icon: nil),
        InstalledDesktopApp(name: "微信", target: "WeChat.exe", icon: nil),
        InstalledDesktopApp(name: "QQ", target: "QQ.exe", icon: nil),
        InstalledDesktopApp(name: "记事本", target: "notepad.exe", icon: nil),
        InstalledDesktopApp(name: "任务管理器", target: "taskmgr.exe", icon: nil),
        InstalledDesktopApp(name: "命令提示符", target: "cmd.exe", icon: nil),
    ]

    private static func key(for deviceId: String) -> String { "qlink_ios_desktop_apps_v2_\(deviceId)" }

    static func load(deviceId: String) -> [InstalledDesktopApp] {
        guard let data = UserDefaults.standard.data(forKey: key(for: deviceId)),
              let arr = try? JSONDecoder().decode([InstalledDesktopApp].self, from: data) else { return [] }
        return arr
    }

    static func save(_ apps: [InstalledDesktopApp], deviceId: String) {
        if let data = try? JSONEncoder().encode(apps) {
            UserDefaults.standard.set(data, forKey: key(for: deviceId))
        }
    }
}

private final class DesktopAppIconImageCache {
    static let shared = DesktopAppIconImageCache()
    private let cache: NSCache<NSString, UIImage> = {
        let c = NSCache<NSString, UIImage>()
        c.countLimit = 180
        c.totalCostLimit = 8 * 1024 * 1024
        return c
    }()
    private let decodeQueue = DispatchQueue(label: "io.qlink.ios.appicon.decode", qos: .utility)

    private func cacheKey(for raw: String) -> NSString {
        NSString(string: "\(raw.count)_\(raw.prefix(48))")
    }

    func cachedImage(for raw: String?) -> UIImage? {
        guard let raw, !raw.isEmpty else { return nil }
        return cache.object(forKey: cacheKey(for: raw))
    }

    func decodeAsync(for raw: String?, completion: @escaping @Sendable (UIImage?) -> Void) {
        guard let raw, !raw.isEmpty else {
            completion(nil)
            return
        }
        let key = cacheKey(for: raw)
        if let hit = cache.object(forKey: key) {
            completion(hit)
            return
        }
        decodeQueue.async { [weak self] in
            guard let self else { return }
            var b64: String
            if let range = raw.range(of: "base64,") {
                b64 = String(raw[range.upperBound...])
            } else if let comma = raw.firstIndex(of: ",") {
                b64 = String(raw[raw.index(after: comma)...])
            } else {
                b64 = raw
            }
            b64 = b64.trimmingCharacters(in: .whitespacesAndNewlines)
                .replacingOccurrences(of: "\r", with: "")
                .replacingOccurrences(of: "\n", with: "")
            let rem = b64.count % 4
            if rem != 0 {
                b64 += String(repeating: "=", count: 4 - rem)
            }
            guard let data = Data(base64Encoded: b64, options: .ignoreUnknownCharacters),
                  let img = UIImage(data: data) else {
                completion(nil)
                return
            }
            let cost = Int(img.size.width * img.size.height * img.scale * img.scale * 4)
            self.cache.setObject(img, forKey: key, cost: cost)
            completion(img)
        }
    }
}

private struct DesktopAppIconBadge: View {
    let app: InstalledDesktopApp
    var size: CGFloat = 34
    @State private var decodedImage: UIImage?

    var body: some View {
        let activeImage = decodedImage ?? DesktopAppIconImageCache.shared.cachedImage(for: app.icon)
        Group {
            if let img = activeImage {
                Image(uiImage: img)
                    .renderingMode(.original)
                    .resizable()
                    .interpolation(.high)
                    .scaledToFit()
                    .frame(width: size, height: size)
                    .clipShape(RoundedRectangle(cornerRadius: size * 0.22, style: .continuous))
            } else {
                let palette: [Color] = [.blue, .orange, .purple, .green, .red, .teal, .indigo]
                let idx = abs(app.name.hashValue) % palette.count
                ZStack {
                    RoundedRectangle(cornerRadius: size * 0.22, style: .continuous)
                        .fill(palette[idx].opacity(0.16))
                    Text(String(app.name.prefix(1)).uppercased())
                        .font(.system(size: size * 0.44, weight: .bold))
                        .foregroundStyle(palette[idx])
                }
                .frame(width: size, height: size)
            }
        }
        .task(id: app.icon) {
            if let hit = DesktopAppIconImageCache.shared.cachedImage(for: app.icon) {
                decodedImage = hit
                return
            }
            let rawIcon = app.icon
            let img: UIImage? = await withCheckedContinuation { cont in
                DesktopAppIconImageCache.shared.decodeAsync(for: rawIcon) { result in
                    cont.resume(returning: result)
                }
            }
            if !Task.isCancelled {
                decodedImage = img
            }
        }
    }
}

// MARK: - 3. Device Detail View (Real Wallpaper + Detailed Hardware Specs + Working Device Info & App Sheets)
private struct IOSDeviceDetailView: View {
    let device: AccountDevice
    let isSelf: Bool
    var localDeviceId: String = ""
    var isNudging: Bool = false
    var onNudge: (() -> Void)? = nil
    var onTakeover: (() -> Void)? = nil
    let onBack: () -> Void
    let onEnterDesktop: (_ viewOnly: Bool, _ muteOverride: Bool?, _ relayOverride: Bool?, _ launchAppTarget: String?) -> Void
    let onToggleFavorite: () -> Void
    let onRename: (String) -> Void
    let onRemove: () async -> String?
    let onToast: (String) -> Void

    private var effectiveOnline: Bool {
        device.online || isSelf
    }

    private var busyByOther: Bool {
        !isSelf && device.isDesktop && device.remoteControlAvailable && device.isControlledByOther(localDeviceId: localDeviceId)
    }

    private var controlBlockReason: String? {
        isSelf ? "不能远程控制本机" : device.remoteControlBlockReason
    }

    private var canControlNow: Bool { controlBlockReason == nil }

    private var resolvedHardware: DeviceHardware? {
        if !isSelf { return device.hardware }
        let local = IOSDeviceHardwareCollector.collectHardware()
        let remote = device.hardware
        return DeviceHardware(
            cpu: (remote?.cpu?.isEmpty == false) ? remote?.cpu : local.cpu,
            gpu: (remote?.gpu?.isEmpty == false) ? remote?.gpu : local.gpu,
            ram_gb: ((remote?.ram_gb ?? 0) > 0) ? remote?.ram_gb : local.ram_gb,
            os_version: (remote?.os_version?.isEmpty == false) ? remote?.os_version : local.os_version,
            screen: (remote?.screen?.isEmpty == false) ? remote?.screen : local.screen,
            lan_ip: (remote?.lan_ip?.isEmpty == false) ? remote?.lan_ip : local.lan_ip
        )
    }

    @State private var showMoreSheet = false
    @State private var showAddAppSheet = false
    @State private var showManageAppsSheet = false
    @State private var aliasDraft = ""
    @State private var savedApps: [InstalledDesktopApp] = []
    @State private var appSearchQuery = ""
    @State private var selectedAppIds: Set<String> = []

    private var availableCatalog: [InstalledDesktopApp] {
        if let remote = device.installed_apps, !remote.isEmpty {
            return remote
        }
        return IOSQuickDesktopAppsStore.fallbackCatalog
    }

    private var filteredCatalog: [InstalledDesktopApp] {
        let q = appSearchQuery.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        if q.isEmpty { return availableCatalog }
        return availableCatalog.filter { $0.name.lowercased().contains(q) }
    }

    var body: some View {
        GeometryReader { geo in
            let w = geo.size.width
            let isLandscape = geo.size.width > geo.size.height
            // Only enter 2-column split in true iPad Landscape (prevents 12.9" iPad Portrait 1024pt squishing!)
            let isTwoCol = isLandscape && w >= 900
            let isWide = w >= 640
            let hPad: CGFloat = isTwoCol ? 32 : (isWide ? 24 : 18)
            let maxContentW: CGFloat = isTwoCol ? 1160 : (isWide ? 760 : .infinity)
            let heroH: CGFloat = device.isDesktop ? (isWide ? 268 : 214) : (isWide ? 186 : 156)

            let hardwareSection = VStack(alignment: .leading, spacing: 12) {
                HStack {
                    Text("设备配置")
                        .font(.subheadline.weight(.semibold))
                        .foregroundStyle(qTextSecondary)
                    Spacer()
                    Button {
                        UIPasteboard.general.string = device.short_id ?? device.device_id
                        onToast("已复制设备编号")
                    } label: {
                        HStack(spacing: 4) {
                            Text("ID \(device.formattedShortId)")
                                .font(.system(size: 12, weight: .medium, design: .monospaced))
                            Image(systemName: "doc.on.doc")
                                .font(.system(size: 10))
                        }
                        .foregroundStyle(qBrandBlue)
                    }
                    .buttonStyle(.plain)
                }

                let hw = resolvedHardware
                VStack(spacing: 11) {
                    kvRow(device.isDesktop ? "处理器" : "芯片", hw?.cpu?.isEmpty == false ? hw!.cpu! : "—")
                    Divider()
                    kvRow(device.isDesktop ? "显卡" : "机型", hw?.gpu?.isEmpty == false ? hw!.gpu! : "—")
                    Divider()
                    kvRow("内存", (hw?.ram_gb ?? 0) > 0 ? "\(hw!.ram_gb!) GB" : "—")
                    Divider()
                    kvRow(device.isDesktop ? "显示器" : "屏幕", hw?.screen?.isEmpty == false ? hw!.screen! : "—")
                    Divider()
                    kvRow(device.isDesktop ? "操作系统" : "系统", hw?.os_version?.isEmpty == false ? hw!.os_version! : device.os_name.uppercased())
                    Divider()
                    kvRow("局域网 IP", hw?.lan_ip?.isEmpty == false ? hw!.lan_ip! : "—")
                    Divider()
                    kvRow(device.isDesktop ? "主机名" : "设备名称", device.hostname)
                }
                .padding(16)
                .background(Color.white, in: RoundedRectangle(cornerRadius: 18, style: .continuous))
            }

            VStack(spacing: 0) {
                // Pinned top chrome batched in AdaptiveGlassContainer (zero .glassEffect inside ScrollView)
                AdaptiveGlassContainer(spacing: 10) {
                    HStack(spacing: 10) {
                        LiquidGlassBackButton(action: onBack)

                        HStack(spacing: 5) {
                            if busyByOther {
                                Circle()
                                    .fill(Color.orange)
                                    .frame(width: 7, height: 7)
                                Text("被控中")
                                    .font(.caption.weight(.semibold))
                                    .foregroundStyle(.white)
                            } else {
                                OnlinePulseDot(online: effectiveOnline, size: 7)
                                Text(effectiveOnline ? "在线" : "离线")
                                    .font(.caption.weight(.medium))
                                    .foregroundStyle(effectiveOnline ? .white : qTextSecondary)
                            }
                        }
                        .padding(.horizontal, 10)
                        .padding(.vertical, 5)
                        .background(
                            busyByOther
                                ? Color(red: 0.22, green: 0.14, blue: 0.06)
                                : (effectiveOnline ? Color(red: 0.10, green: 0.12, blue: 0.17) : Color(red: 0.86, green: 0.88, blue: 0.92)),
                            in: Capsule()
                        )

                        Text(device.displayLabel)
                            .font(.system(size: isWide ? 22 : 20, weight: .bold))
                            .foregroundStyle(qTextPrimary)
                            .lineLimit(1)

                        Spacer()

                        Button {
                            showMoreSheet = true
                        } label: {
                            Image(systemName: "ellipsis")
                                .font(.system(size: 16, weight: .semibold))
                                .foregroundStyle(qTextSecondary)
                                .frame(width: 40, height: 40)
                                .liquidGlassCircle()
                        }
                        .buttonStyle(AppleSpringButtonStyle())
                        .accessibilityLabel("设备信息")

                        Button(action: onToggleFavorite) {
                            Image(systemName: (device.is_favorite ?? false) ? "star.fill" : "star")
                                .font(.system(size: 16, weight: .semibold))
                                .foregroundStyle((device.is_favorite ?? false) ? Color.orange : qTextSecondary)
                                .frame(width: 40, height: 40)
                                .liquidGlassCircle()
                        }
                        .buttonStyle(AppleSpringButtonStyle())
                    }
                }
                .frame(maxWidth: maxContentW, alignment: .leading)
                .padding(.horizontal, hPad)
                .padding(.top, 6)
                .padding(.bottom, 10)
                .frame(maxWidth: .infinity)

                ScrollView(showsIndicators: false) {
                    VStack(alignment: .leading, spacing: 16) {
                        let primaryColumn = VStack(alignment: .leading, spacing: 16) {
                            // Hero Card (Desktop: wallpaper + Enter Desktop + 4-Action Bar; Mobile: clean status badge, no PC CTA)
                            VStack(spacing: 0) {
                                ZStack {
                                    DeviceRealWallpaperView(
                                        wallpaperB64: device.wallpaper_b64,
                                        isDesktop: device.isDesktop,
                                        online: effectiveOnline
                                    )
                                    .frame(height: heroH)
                                    .clipShape(
                                        device.isDesktop
                                            ? SelectiveCornerShape(corners: [.topLeft, .topRight], radius: 20)
                                            : SelectiveCornerShape(corners: [.topLeft, .topRight, .bottomLeft, .bottomRight], radius: 20)
                                    )
                                    .contentShape(Rectangle())
                                    .onTapGesture {
                            guard device.isDesktop else { return }
                            if busyByOther {
                                onToast("该设备正在被「\(device.controllerDisplayName)」控制中，可点击提醒对方")
                            } else if canControlNow {
                                onEnterDesktop(false, nil, nil, nil)
                            } else if let reason = controlBlockReason {
                                onToast(reason)
                            }
                        }

                        VStack(spacing: 9) {
                            Spacer()
                            if !device.isDesktop {
                                HStack(spacing: 6) {
                                    Image(systemName: "iphone")
                                        .font(.caption.weight(.semibold))
                                    Text(isSelf ? "当前本机 · 移动控制端" : (effectiveOnline ? "移动设备在线" : "移动设备离线"))
                                        .font(.footnote.weight(.semibold))
                                }
                                .foregroundStyle(.white)
                                .padding(.horizontal, 16)
                                .padding(.vertical, 8)
                                .darkLiquidGlass(in: Capsule(), interactive: false)
                            } else if busyByOther {
                                HStack(spacing: 6) {
                                    Circle()
                                        .fill(Color.orange)
                                        .frame(width: 7, height: 7)
                                    Text("正在被「\(device.controllerDisplayName)」控制")
                                        .font(.footnote.weight(.semibold))
                                        .foregroundStyle(.white)
                                        .lineLimit(1)
                                }
                                .padding(.horizontal, 16)
                                .padding(.vertical, 8)
                                .darkLiquidGlass(in: Capsule(), interactive: false)

                                HStack(spacing: 10) {
                                    if let onNudge {
                                        Button(action: onNudge) {
                                            HStack(spacing: 5) {
                                                Image(systemName: "bell.badge.fill")
                                                    .font(.caption.weight(.bold))
                                                Text(isNudging ? "已发送提醒" : "提醒对方")
                                                    .font(.footnote.weight(.semibold))
                                            }
                                            .foregroundStyle(.white)
                                            .padding(.horizontal, 16)
                                            .padding(.vertical, 8)
                                            .background(
                                                Capsule()
                                                    .fill(Color.orange.opacity(isNudging ? 0.62 : 0.94))
                                                    .shadow(color: Color.orange.opacity(0.35), radius: 10, y: 3)
                                            )
                                        }
                                        .buttonStyle(AppleSpringButtonStyle())
                                        .disabled(isNudging)
                                    }
                                    if let onTakeover {
                                        Button(action: onTakeover) {
                                            HStack(spacing: 5) {
                                                Image(systemName: "bolt.shield.fill")
                                                    .font(.caption.weight(.bold))
                                                Text("强制接管")
                                                    .font(.footnote.weight(.semibold))
                                            }
                                            .foregroundStyle(.white)
                                            .padding(.horizontal, 16)
                                            .padding(.vertical, 8)
                                            .background(
                                                Capsule()
                                                    .fill(Color.red.opacity(0.92))
                                                    .shadow(color: Color.red.opacity(0.35), radius: 10, y: 3)
                                            )
                                        }
                                        .buttonStyle(AppleSpringButtonStyle())
                                    }
                                }
                            } else {
                                Button {
                                    if canControlNow { onEnterDesktop(false, nil, nil, nil) }
                                    else if let reason = controlBlockReason { onToast(reason) }
                                } label: {
                                    HStack(spacing: 5) {
                                        Image(systemName: canControlNow ? "play.fill" : (device.online ? "lock" : "moon.fill"))
                                            .font(.caption.weight(.bold))
                                        Text(canControlNow ? "进入桌面" : (device.online ? "远控不可用" : "设备离线"))
                                            .font(.subheadline.weight(.semibold))
                                        if canControlNow {
                                            Image(systemName: "chevron.right")
                                                .font(.caption.weight(.bold))
                                        }
                                    }
                                    .foregroundStyle(.white)
                                    .padding(.horizontal, 22)
                                    .padding(.vertical, 10)
                                    .darkLiquidGlass(in: Capsule(), interactive: true)
                                }
                                .buttonStyle(AppleSpringButtonStyle())
                            }
                            Spacer()
                        }

                        if let screen = resolvedHardware?.screen, !screen.isEmpty {
                            VStack {
                                Spacer()
                                HStack {
                                    Label(screen, systemImage: device.isDesktop ? "display" : "iphone")
                                        .font(.system(size: 11, weight: .semibold))
                                        .foregroundStyle(.white.opacity(0.92))
                                        .padding(.horizontal, 10)
                                        .padding(.vertical, 4)
                                        .darkLiquidGlass(in: Capsule(), interactive: false)
                                    Spacer()
                                }
                                .padding(12)
                            }
                            .allowsHitTesting(false)
                        }
                    }

                    if device.isDesktop {
                        HStack {
                            detailStripItem("folder.badge.gearshape", "文件传输") {
                                if device.online { onToast("ACTION_FILES") } else { onToast("设备当前离线") }
                            }
                            detailStripItem("play.rectangle", "观看模式") {
                                if busyByOther {
                                    onToast("该设备正在被「\(device.controllerDisplayName)」控制中，可点击提醒对方")
                                } else if canControlNow {
                                    onEnterDesktop(true, nil, nil, nil)
                                } else if let reason = controlBlockReason {
                                    onToast(reason)
                                }
                            }
                            detailStripItem("terminal", "终端") {
                                if canControlNow { onToast("ACTION_TERMINAL") }
                                else if let reason = controlBlockReason { onToast(reason) }
                            }
                            detailStripItem("square.grid.2x2", "更多") {
                                onToast("ACTION_MORE_TOOLS")
                            }
                        }
                        .padding(.vertical, 14)
                    }
                }
                .background(
                    RoundedRectangle(cornerRadius: 20, style: .continuous)
                        .fill(Color.white)
                        .shadow(color: Color.black.opacity(0.05), radius: 12, y: 4)
                )

                // Quick Launch Section (Desktop hosts only)
                if device.isDesktop {
                    HStack {
                        Text("快速启动")
                            .font(.system(size: 16, weight: .bold))
                            .foregroundStyle(qTextPrimary)
                        Spacer()
                        Button {
                            showManageAppsSheet = true
                        } label: {
                            HStack(spacing: 4) {
                                Image(systemName: "square.grid.2x2")
                                    .font(.system(size: 11))
                                Text("应用管理")
                                    .font(.system(size: 12, weight: .medium))
                            }
                            .foregroundStyle(qTextSecondary)
                            .padding(.horizontal, 11)
                            .padding(.vertical, 6)
                            .background(Color.white, in: Capsule())
                            .overlay(Capsule().strokeBorder(Color.black.opacity(0.07), lineWidth: 0.7))
                        }
                        .buttonStyle(AppleSpringButtonStyle())
                    }

                    if savedApps.isEmpty {
                        Button {
                            appSearchQuery = ""
                            selectedAppIds.removeAll()
                            showAddAppSheet = true
                        } label: {
                            VStack(spacing: 8) {
                                Image(systemName: "plus")
                                    .font(.system(size: 18, weight: .semibold))
                                    .foregroundStyle(qTextSecondary)
                                    .frame(width: 40, height: 40)
                                    .background(qBgCanvas, in: Circle())
                                Text("添加应用")
                                    .font(.system(size: 13, weight: .medium))
                                    .foregroundStyle(qTextSecondary)
                            }
                            .frame(maxWidth: .infinity)
                            .frame(height: 126)
                            .background(Color.white.opacity(0.62), in: RoundedRectangle(cornerRadius: 18, style: .continuous))
                            .overlay(
                                RoundedRectangle(cornerRadius: 18, style: .continuous)
                                    .strokeBorder(Color(red: 0.80, green: 0.83, blue: 0.88), style: StrokeStyle(lineWidth: 1, dash: [6, 4]))
                            )
                        }
                        .buttonStyle(AppleSpringButtonStyle())
                    } else {
                        LazyVGrid(columns: [GridItem(.adaptive(minimum: 74), spacing: 12)], spacing: 12) {
                            ForEach(savedApps) { app in
                                Button {
                                    if canControlNow {
                                        onEnterDesktop(false, nil, nil, app.target)
                                    } else if let reason = controlBlockReason {
                                        onToast(reason)
                                    }
                                } label: {
                                    VStack(spacing: 6) {
                                        DesktopAppIconBadge(app: app, size: 42)
                                        Text(app.name)
                                            .font(.system(size: 11.5, weight: .medium))
                                            .foregroundStyle(qTextPrimary)
                                            .lineLimit(1)
                                    }
                                    .frame(maxWidth: .infinity)
                                    .padding(.vertical, 10)
                                    .padding(.horizontal, 6)
                                    .background(Color.white, in: RoundedRectangle(cornerRadius: 16, style: .continuous))
                                }
                                .buttonStyle(AppleSpringButtonStyle())
                            }

                            Button {
                                appSearchQuery = ""
                                selectedAppIds.removeAll()
                                showAddAppSheet = true
                            } label: {
                                VStack(spacing: 6) {
                                    Image(systemName: "plus")
                                        .font(.system(size: 18, weight: .semibold))
                                        .foregroundStyle(qTextSecondary)
                                        .frame(width: 42, height: 42)
                                        .background(qBgCanvas, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                                    Text("添加应用")
                                        .font(.system(size: 11.5, weight: .medium))
                                        .foregroundStyle(qTextSecondary)
                                        .lineLimit(1)
                                }
                                .frame(maxWidth: .infinity)
                                .padding(.vertical, 10)
                                .padding(.horizontal, 6)
                                .background(Color.white.opacity(0.75), in: RoundedRectangle(cornerRadius: 16, style: .continuous))
                            }
                            .buttonStyle(AppleSpringButtonStyle())
                        }
                    }
                }
                    }

                    if isTwoCol {
                        HStack(alignment: .top, spacing: 20) {
                            primaryColumn
                                .frame(maxWidth: .infinity)
                            hardwareSection
                                .frame(width: min(400, max(320, (w - hPad * 2) * 0.37)))
                        }
                    } else {
                        primaryColumn
                        hardwareSection
                    }
                }
                .frame(maxWidth: maxContentW, alignment: .leading)
                .padding(.horizontal, hPad)
                .padding(.top, 6)
                .padding(.bottom, 28)
                .frame(maxWidth: .infinity)
            }
            }
        }
        .sheet(isPresented: $showMoreSheet) {
            DeviceInfoActionSheet(
                device: device,
                isSelf: isSelf,
                onRename: { newName in
                    onRename(newName)
                    showMoreSheet = false
                },
                onCopyId: {
                    UIPasteboard.general.string = device.short_id ?? device.device_id
                    showMoreSheet = false
                    onToast("已复制设备编号")
                },
                onToggleFavorite: {
                    onToggleFavorite()
                    showMoreSheet = false
                },
                onForceRelayConnect: {
                    showMoreSheet = false
                    onEnterDesktop(false, nil, true, nil)
                },
                onRemove: {
                    let err = await onRemove()
                    if err == nil {
                        await MainActor.run {
                            showMoreSheet = false
                        }
                    }
                    return err
                },
                onClose: { showMoreSheet = false }
            )
            .presentationDetents([.height(isSelf ? 360 : 464)])
            .presentationDragIndicator(.visible)
            .applyRoundedFont()
        }
        // Req 5: Exact Image-5 "添加应用" Desktop App Picker Sheet
        .sheet(isPresented: $showAddAppSheet) {
            NavigationStack {
                VStack(spacing: 0) {
                    // Search Bar ("查找应用")
                    HStack(spacing: 8) {
                        Image(systemName: "magnifyingglass")
                            .foregroundStyle(qTextSecondary)
                        TextField("查找应用", text: $appSearchQuery)
                            .textInputAutocapitalization(.never)
                            .autocorrectionDisabled()
                        if !appSearchQuery.isEmpty {
                            Button { appSearchQuery = "" } label: {
                                Image(systemName: "xmark.circle.fill")
                                    .foregroundStyle(qTextSecondary)
                            }
                            .buttonStyle(.plain)
                        }
                    }
                    .padding(.horizontal, 12)
                    .padding(.vertical, 9)
                    .background(Color(red: 0.94, green: 0.95, blue: 0.97), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                    .padding(.horizontal, 16)
                    .padding(.top, 8)
                    .padding(.bottom, 10)

                    List {
                        Section {
                            ForEach(filteredCatalog) { app in
                                let alreadyAdded = savedApps.contains(where: { $0.target == app.target })
                                let isSelected = selectedAppIds.contains(app.id) || alreadyAdded
                                Button {
                                    guard !alreadyAdded else { return }
                                    if selectedAppIds.contains(app.id) {
                                        selectedAppIds.remove(app.id)
                                    } else {
                                        selectedAppIds.insert(app.id)
                                    }
                                } label: {
                                    HStack(spacing: 14) {
                                        Image(systemName: isSelected ? "checkmark.square.fill" : "square")
                                            .font(.system(size: 20, weight: .regular))
                                            .foregroundStyle(
                                                alreadyAdded ? qTextSecondary.opacity(0.5) : (isSelected ? qBrandBlue : Color(white: 0.68))
                                            )
                                        DesktopAppIconBadge(app: app, size: 32)
                                        Text(app.name)
                                            .font(.system(size: 16, weight: .medium))
                                            .foregroundStyle(alreadyAdded ? qTextSecondary : qTextPrimary)
                                            .lineLimit(1)
                                        Spacer()
                                        if alreadyAdded {
                                            Text("已添加")
                                                .font(.caption)
                                                .foregroundStyle(qTextSecondary)
                                        }
                                    }
                                    .padding(.vertical, 3)
                                    .contentShape(Rectangle())
                                }
                                .buttonStyle(.plain)
                                .listRowBackground(Color.white)
                            }
                        }
                    }
                    .listStyle(.insetGrouped)
                    .scrollContentBackground(.hidden)
                    .background(qBgCanvas)
                }
                .background(qBgCanvas.ignoresSafeArea())
                .navigationTitle("添加应用")
                .navigationBarTitleDisplayMode(.inline)
                .toolbar {
                    ToolbarItem(placement: .cancellationAction) {
                        Button("取消") { showAddAppSheet = false }
                    }
                    ToolbarItem(placement: .confirmationAction) {
                        Button("添加") {
                            let picked = availableCatalog.filter { selectedAppIds.contains($0.id) }
                            var merged = savedApps
                            for p in picked where !merged.contains(where: { $0.target == p.target }) {
                                merged.append(p)
                            }
                            savedApps = merged
                            IOSQuickDesktopAppsStore.save(merged, deviceId: device.device_id)
                            showAddAppSheet = false
                            if !picked.isEmpty {
                                onToast("已添加 \(picked.count) 个桌面应用")
                            }
                        }
                        .fontWeight(.semibold)
                        .disabled(selectedAppIds.isEmpty)
                    }
                }
            }
            .presentationDetents([.large])
            .applyRoundedFont()
        }
        // Req 11 & 1: Dedicated "应用管理" sheet with native iOS left-swipe delete!
        .sheet(isPresented: $showManageAppsSheet) {
            NavigationStack {
                Group {
                    if savedApps.isEmpty {
                        VStack(spacing: 12) {
                            Image(systemName: "square.grid.2x2")
                                .font(.system(size: 36))
                                .foregroundStyle(qTextSecondary)
                            Text("暂未添加快速启动应用")
                                .font(.subheadline.weight(.medium))
                                .foregroundStyle(qTextSecondary)
                            Button("去添加电脑桌面应用") {
                                showManageAppsSheet = false
                                DispatchQueue.main.asyncAfter(deadline: .now() + 0.25) {
                                    appSearchQuery = ""
                                    selectedAppIds.removeAll()
                                    showAddAppSheet = true
                                }
                            }
                            .font(.subheadline.weight(.semibold))
                            .foregroundStyle(.white)
                            .padding(.horizontal, 18)
                            .padding(.vertical, 10)
                            .background(qBrandBlue, in: Capsule())
                        }
                        .frame(maxWidth: .infinity, maxHeight: .infinity)
                        .background(qBgCanvas)
                    } else {
                        List {
                            Section("已添加的电脑应用（左滑删除）") {
                                ForEach(savedApps) { app in
                                    HStack(spacing: 12) {
                                        DesktopAppIconBadge(app: app, size: 32)
                                        VStack(alignment: .leading, spacing: 2) {
                                            Text(app.name)
                                                .font(.subheadline.weight(.semibold))
                                                .foregroundStyle(qTextPrimary)
                                            Text(app.target)
                                                .font(.caption2.monospaced())
                                                .foregroundStyle(qTextSecondary)
                                                .lineLimit(1)
                                        }
                                    }
                                    .swipeActions(edge: .trailing, allowsFullSwipe: true) {
                                        Button(role: .destructive) {
                                            withAnimation {
                                                savedApps.removeAll { $0.id == app.id }
                                                IOSQuickDesktopAppsStore.save(savedApps, deviceId: device.device_id)
                                            }
                                            onToast("已移除 \(app.name)")
                                        } label: {
                                            Label("删除", systemImage: "trash")
                                        }
                                    }
                                }
                            }
                        }
                        .listStyle(.insetGrouped)
                    }
                }
                .navigationTitle("应用管理")
                .navigationBarTitleDisplayMode(.inline)
                .toolbar {
                    ToolbarItem(placement: .cancellationAction) {
                        Button("完成") { showManageAppsSheet = false }
                    }
                    ToolbarItem(placement: .primaryAction) {
                        Button {
                            showManageAppsSheet = false
                            DispatchQueue.main.asyncAfter(deadline: .now() + 0.25) {
                                appSearchQuery = ""
                                selectedAppIds.removeAll()
                                showAddAppSheet = true
                            }
                        } label: {
                            Image(systemName: "plus")
                        }
                    }
                }
            }
            .presentationDetents([.medium, .large])
            .applyRoundedFont()
        }
        .onAppear {
            savedApps = hydrateSavedIcons(IOSQuickDesktopAppsStore.load(deviceId: device.device_id))
        }
        .onChange(of: device.device_id) { newId in
            savedApps = hydrateSavedIcons(IOSQuickDesktopAppsStore.load(deviceId: newId))
        }
        .onChange(of: device.installed_apps) { _ in
            let hydrated = hydrateSavedIcons(savedApps)
            if hydrated != savedApps {
                savedApps = hydrated
                IOSQuickDesktopAppsStore.save(hydrated, deviceId: device.device_id)
            }
        }
    }

    private func hydrateSavedIcons(_ list: [InstalledDesktopApp]) -> [InstalledDesktopApp] {
        guard let remote = device.installed_apps, !remote.isEmpty else { return list }
        return list.map { app in
            if let ic = app.icon, !ic.isEmpty { return app }
            if let match = remote.first(where: { $0.target.caseInsensitiveCompare(app.target) == .orderedSame || $0.name.caseInsensitiveCompare(app.name) == .orderedSame }),
               let ic = match.icon, !ic.isEmpty {
                return InstalledDesktopApp(name: app.name, target: app.target, icon: ic)
            }
            return app
        }
    }

    private func detailStripItem(_ sf: String, _ title: String, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            VStack(spacing: 6) {
                Image(systemName: sf)
                    .font(.system(size: 19))
                    .foregroundStyle(qTextPrimary)
                Text(title)
                    .font(.caption.weight(.medium))
                    .foregroundStyle(qTextPrimary)
            }
            .frame(maxWidth: .infinity)
        }
        .buttonStyle(AppleSpringButtonStyle())
    }

    private func kvRow(_ k: String, _ v: String) -> some View {
        HStack(spacing: 12) {
            Text(k).font(.subheadline).foregroundStyle(qTextSecondary)
            Spacer(minLength: 8)
            Text(v)
                .font(.subheadline.weight(.medium))
                .foregroundStyle(qTextPrimary)
                .multilineTextAlignment(.trailing)
                .lineLimit(2)
        }
    }
}

/// Lightweight zero-lag pure SwiftUI Device Info sheet (replaces heavy NavigationView + UITableView List)
private struct DeviceInfoActionSheet: View {
    let device: AccountDevice
    let isSelf: Bool
    let onRename: (String) -> Void
    let onCopyId: () -> Void
    let onToggleFavorite: () -> Void
    let onForceRelayConnect: () -> Void
    let onRemove: () async -> String?
    let onClose: () -> Void

    @State private var aliasDraft: String
    @State private var isRemoving = false
    @State private var removeError: String? = nil

    init(
        device: AccountDevice,
        isSelf: Bool,
        onRename: @escaping (String) -> Void,
        onCopyId: @escaping () -> Void,
        onToggleFavorite: @escaping () -> Void,
        onForceRelayConnect: @escaping () -> Void,
        onRemove: @escaping () async -> String?,
        onClose: @escaping () -> Void
    ) {
        self.device = device
        self.isSelf = isSelf
        self.onRename = onRename
        self.onCopyId = onCopyId
        self.onToggleFavorite = onToggleFavorite
        self.onForceRelayConnect = onForceRelayConnect
        self.onRemove = onRemove
        self.onClose = onClose
        _aliasDraft = State(initialValue: device.displayLabel)
    }

    var body: some View {
        VStack(spacing: 14) {
            HStack {
                Text("设备信息")
                    .font(.system(size: 17, weight: .bold))
                    .foregroundStyle(qTextPrimary)
                Spacer()
                Button("关闭", action: onClose)
                    .font(.system(size: 14, weight: .semibold))
                    .foregroundStyle(qTextSecondary)
                    .padding(.horizontal, 12)
                    .padding(.vertical, 6)
                    .background(Color.black.opacity(0.06), in: Capsule())
                    .buttonStyle(.plain)
            }
            .padding(.top, 14)

            // Rename card
            VStack(alignment: .leading, spacing: 6) {
                Text("备注名称")
                    .font(.caption.weight(.semibold))
                    .foregroundStyle(qTextSecondary)
                    .padding(.leading, 4)
                HStack(spacing: 10) {
                    TextField("输入设备备注", text: $aliasDraft)
                        .font(.subheadline)
                        .foregroundStyle(qTextPrimary)
                        .padding(.horizontal, 12)
                        .frame(height: 40)
                        .background(qBgCanvas, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                    Button {
                        let trimmed = aliasDraft.trimmingCharacters(in: .whitespacesAndNewlines)
                        if !trimmed.isEmpty { onRename(trimmed) }
                    } label: {
                        Text("保存")
                            .font(.subheadline.weight(.semibold))
                            .foregroundStyle(.white)
                            .padding(.horizontal, 16)
                            .frame(height: 40)
                            .background(qBrandBlue, in: Capsule())
                    }
                    .buttonStyle(.plain)
                    .disabled(aliasDraft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                    .opacity(aliasDraft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? 0.45 : 1)
                }
                .padding(10)
                .background(Color.white, in: RoundedRectangle(cornerRadius: 16, style: .continuous))
            }

            // Quick Actions Card
            VStack(spacing: 0) {
                sheetRow(icon: "doc.on.doc", title: "复制设备编号 (\(device.formattedShortId))", tint: qBrandBlue, action: onCopyId)
                Divider().padding(.leading, 44)
                sheetRow(
                    icon: (device.is_favorite ?? false) ? "star.slash" : "star.fill",
                    title: (device.is_favorite ?? false) ? "取消收藏" : "收藏此设备",
                    tint: .orange,
                    action: onToggleFavorite
                )
                if device.isDesktop && device.remoteControlAvailable && !isSelf {
                    Divider().padding(.leading, 44)
                    sheetRow(icon: "network", title: "强制中转连接", tint: .indigo, action: onForceRelayConnect)
                }
            }
            .background(Color.white, in: RoundedRectangle(cornerRadius: 16, style: .continuous))

            if !isSelf {
                VStack(spacing: 6) {
                    Button {
                        guard !isRemoving else { return }
                        UIImpactFeedbackGenerator(style: .medium).impactOccurred()
                        isRemoving = true
                        removeError = nil
                        Task { @MainActor in
                            let err = await onRemove()
                            isRemoving = false
                            if let err {
                                removeError = err
                            }
                        }
                    } label: {
                        HStack(spacing: 8) {
                            if isRemoving {
                                ProgressView()
                                    .tint(.red)
                                    .scaleEffect(0.85)
                                Text("正在移除设备...")
                                    .font(.subheadline.weight(.semibold))
                            } else {
                                Image(systemName: "trash")
                                    .font(.system(size: 14, weight: .semibold))
                                Text("从账号中移除设备")
                                    .font(.subheadline.weight(.semibold))
                            }
                        }
                        .foregroundStyle(.red)
                        .frame(maxWidth: .infinity)
                        .frame(height: 44)
                        .background(Color.red.opacity(0.1), in: Capsule())
                        .contentShape(Capsule())
                    }
                    .buttonStyle(.plain)
                    .disabled(isRemoving)

                    if let removeError {
                        Text(removeError)
                            .font(.caption)
                            .foregroundStyle(.red)
                            .multilineTextAlignment(.center)
                    }
                }
            }

            Spacer(minLength: 0)
        }
        .padding(.horizontal, 18)
        .padding(.bottom, 14)
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .top)
        .background(qBgCanvas.ignoresSafeArea())
    }

    private func sheetRow(icon: String, title: String, tint: Color, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            HStack(spacing: 12) {
                Image(systemName: icon)
                    .font(.system(size: 14, weight: .semibold))
                    .foregroundStyle(tint)
                    .frame(width: 28, height: 28)
                    .background(tint.opacity(0.12), in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                Text(title)
                    .font(.subheadline.weight(.medium))
                    .foregroundStyle(qTextPrimary)
                Spacer()
                Image(systemName: "chevron.right")
                    .font(.system(size: 11, weight: .semibold))
                    .foregroundStyle(qTextSecondary.opacity(0.6))
            }
            .padding(.horizontal, 12)
            .padding(.vertical, 11)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
    }
}

// MARK: - 4. QR Authorization Confirmation Screen
private struct IOSQrAuthConfirmView: View {
    let info: QrScanInfo
    let onConfirm: () -> Void
    let onCancel: () -> Void

    var body: some View {
        VStack(spacing: 20) {
            HStack {
                LiquidGlassBackButton(action: onCancel)
                Spacer()
            }
            .padding(.top, 8)

            Spacer().frame(height: 22)

            QlinkLogoView(size: 64)

            Text("登录至 \(info.os_name.lowercased().contains("win") ? "Windows" : info.os_name)")
                .font(.system(size: 22, weight: .bold))
                .foregroundStyle(qTextPrimary)

            VStack(spacing: 12) {
                HStack {
                    Text("设备").foregroundStyle(qTextSecondary)
                    Spacer()
                    Text(info.device_name).fontWeight(.semibold).foregroundStyle(qTextPrimary)
                }
            }
            .font(.subheadline)
            .padding(16)
            .background(Color.white, in: RoundedRectangle(cornerRadius: 16, style: .continuous))

            Spacer()

            Button(action: onConfirm) {
                Text("确认登录")
                    .font(.headline)
                    .foregroundStyle(.white)
                    .frame(maxWidth: .infinity)
                    .frame(height: 50)
                    .background(qBrandBlue, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
            }
            .buttonStyle(AppleSpringButtonStyle())

            Button(action: onCancel) {
                Text("取消")
                    .font(.headline)
                    .foregroundStyle(qBrandBlue)
                    .frame(maxWidth: .infinity)
                    .frame(height: 48)
                    .background(qBrandBlueSoft, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
            }
            .buttonStyle(AppleSpringButtonStyle())
            .padding(.bottom, 12)
        }
        .padding(.horizontal, 24)
        .background(qBgCanvas.ignoresSafeArea())
    }
}

// MARK: - 5. Remote Assist & Clean Folded "我的" Tab
private struct IOSRemoteAssistTab: View {
    let favorites: [AccountDevice]
    var localDeviceId: String = ""
    @ObservedObject var permissionsManager: SystemPermissionsManager
    let onConnectPartner: (String, String) -> Void
    let onOpenDevice: (AccountDevice) -> Void
    @State private var partnerId = ""
    @State private var assistCode = ""
    @State private var showRecentSheet = false
    @State private var showFavoritesSheet = false
    @State private var recentItems: [IOSRecentConnection] = []

    var body: some View {
        GeometryReader { geo in
            let w = geo.size.width
            let isLandscape = geo.size.width > geo.size.height
            let isPad = QlinkOrientationManager.isPad
            let isTwoCol = isLandscape && w >= 860
            let isWide = w >= 640
            let hPad: CGFloat = isTwoCol ? 32 : (isWide ? 24 : 18)
            let maxContentW: CGFloat = isTwoCol ? 1120 : (isWide ? 740 : .infinity)
            let favCols = Array(repeating: GridItem(.flexible(), spacing: 14), count: (isLandscape && w >= 1020) ? 3 : (isWide ? 2 : 1))

            let partnerCard = VStack(alignment: .leading, spacing: 12) {
                Text("连接伙伴设备").font(.headline).foregroundStyle(qTextPrimary)
                TextField("输入 9 位设备编号或永久 ID", text: $partnerId)
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
                    .padding(13)
                    .background(qBgCanvas, in: RoundedRectangle(cornerRadius: 12))
                TextField("协助验证码 (同账号直连可留空)", text: $assistCode)
                    .textInputAutocapitalization(.characters)
                    .autocorrectionDisabled()
                    .padding(13)
                    .background(qBgCanvas, in: RoundedRectangle(cornerRadius: 12))
                Button {
                    let cleaned = partnerId.replacingOccurrences(of: " ", with: "").trimmingCharacters(in: .whitespacesAndNewlines)
                    let cleanCode = assistCode.trimmingCharacters(in: .whitespacesAndNewlines)
                    if !cleaned.isEmpty { onConnectPartner(cleaned, cleanCode) }
                } label: {
                    Text("开始远控")
                        .font(.headline)
                        .foregroundStyle(.white)
                        .frame(maxWidth: .infinity)
                        .frame(height: 48)
                        .background(
                            partnerId.trimmingCharacters(in: .whitespaces).isEmpty ? qBrandBlue.opacity(0.48) : qBrandBlue,
                            in: RoundedRectangle(cornerRadius: 14, style: .continuous)
                        )
                }
                .buttonStyle(AppleSpringButtonStyle())
                .disabled(partnerId.trimmingCharacters(in: .whitespaces).isEmpty)

                // Req 4: Exact Image-4 "最近连接 | 收藏设备" blue action links
                HStack(spacing: 18) {
                    Spacer()
                    Button {
                        recentItems = IOSRecentConnectionStore.load()
                        showRecentSheet = true
                    } label: {
                        Text("最近连接")
                            .font(.subheadline.weight(.medium))
                            .foregroundStyle(qBrandBlue)
                    }
                    .buttonStyle(.plain)

                    Rectangle()
                        .fill(Color(white: 0.84))
                        .frame(width: 1, height: 14)

                    Button {
                        showFavoritesSheet = true
                    } label: {
                        Text("收藏设备")
                            .font(.subheadline.weight(.medium))
                            .foregroundStyle(qBrandBlue)
                    }
                    .buttonStyle(.plain)
                    Spacer()
                }
                .padding(.top, 4)
            }
            .padding(18)
            .background(
                RoundedRectangle(cornerRadius: 20, style: .continuous)
                    .fill(Color.white)
                    .shadow(color: Color.black.opacity(0.03), radius: 8, y: 2)
            )

            ScrollView(showsIndicators: false) {
                VStack(alignment: .leading, spacing: 16) {
                    Text("远程协助")
                        .font(.system(size: isWide ? 30 : 28, weight: .bold))
                        .foregroundStyle(qTextPrimary)
                        .padding(.top, 8)

                    IOSLocalNetworkDeniedBanner(permissionsManager: permissionsManager)

                    partnerCard

                    // On iPad, surface Recent Connections inline below to eliminate bottom blank void
                    if isPad {
                        VStack(alignment: .leading, spacing: 10) {
                            HStack {
                                Text("最近连接")
                                    .font(.subheadline.weight(.semibold))
                                    .foregroundStyle(qTextSecondary)
                                Spacer()
                                if !recentItems.isEmpty {
                                    Text("\(recentItems.count) 条记录")
                                        .font(.caption)
                                        .foregroundStyle(qTextSecondary)
                                }
                            }
                            if recentItems.isEmpty {
                                HStack(spacing: 10) {
                                    Image(systemName: "clock.arrow.circlepath")
                                        .font(.system(size: 18))
                                        .foregroundStyle(qTextSecondary)
                                    Text("连接过的伙伴设备会显示在这里，方便一键重连")
                                        .font(.footnote)
                                        .foregroundStyle(qTextSecondary)
                                    Spacer()
                                }
                                .padding(16)
                                .background(
                                    RoundedRectangle(cornerRadius: 16, style: .continuous)
                                        .fill(Color.white)
                                        .shadow(color: Color.black.opacity(0.03), radius: 6, y: 2)
                                )
                            } else {
                                LazyVGrid(columns: favCols, spacing: 12) {
                                    ForEach(recentItems.prefix(6)) { item in
                                        Button {
                                            partnerId = item.deviceId
                                            assistCode = item.assistCode ?? ""
                                            onConnectPartner(item.deviceId, item.assistCode ?? "")
                                        } label: {
                                            HStack(spacing: 12) {
                                                Image(systemName: "desktopcomputer")
                                                    .font(.system(size: 16, weight: .semibold))
                                                    .foregroundStyle(qBrandBlue)
                                                    .frame(width: 36, height: 36)
                                                    .background(qBrandBlueSoft, in: Circle())
                                                VStack(alignment: .leading, spacing: 2) {
                                                    Text(item.alias)
                                                        .font(.subheadline.weight(.semibold))
                                                        .foregroundStyle(qTextPrimary)
                                                        .lineLimit(1)
                                                    Text(item.deviceId)
                                                        .font(.caption2.monospaced())
                                                        .foregroundStyle(qTextSecondary)
                                                        .lineLimit(1)
                                                }
                                                Spacer()
                                                Text("直连")
                                                    .font(.caption.weight(.semibold))
                                                    .foregroundStyle(qBrandBlue)
                                                    .padding(.horizontal, 10)
                                                    .padding(.vertical, 5)
                                                    .background(qBrandBlueSoft, in: Capsule())
                                            }
                                            .padding(14)
                                            .background(
                                                RoundedRectangle(cornerRadius: 16, style: .continuous)
                                                    .fill(Color.white)
                                                    .shadow(color: Color.black.opacity(0.03), radius: 6, y: 2)
                                            )
                                        }
                                        .buttonStyle(AppleSpringButtonStyle())
                                    }
                                }
                            }
                        }
                        .padding(.top, 4)
                    }

                    if !favorites.isEmpty {
                        Text("常用收藏").font(.subheadline.weight(.semibold)).foregroundStyle(qTextSecondary)
                        if isWide {
                            LazyVGrid(columns: favCols, spacing: 14) {
                                ForEach(favorites) { dev in
                                    IOSDeviceCard(device: dev, isSelf: dev.device_id == localDeviceId, localDeviceId: localDeviceId) { onOpenDevice(dev) }
                                }
                            }
                        } else {
                            ForEach(favorites) { dev in
                                IOSDeviceCard(device: dev, isSelf: dev.device_id == localDeviceId, localDeviceId: localDeviceId) { onOpenDevice(dev) }
                            }
                        }
                    }
                }
                .frame(maxWidth: maxContentW, alignment: .leading)
                .padding(.horizontal, hPad)
                .padding(.bottom, 24)
                .frame(maxWidth: .infinity)
            }
            .scrollDismissesKeyboard(.interactively)
            .onAppear {
                recentItems = IOSRecentConnectionStore.load()
            }
        }
        .sheet(isPresented: $showRecentSheet) {
            NavigationStack {
                Group {
                    if recentItems.isEmpty {
                        VStack(spacing: 10) {
                            Image(systemName: "clock.arrow.circlepath")
                                .font(.system(size: 34))
                                .foregroundStyle(qTextSecondary)
                            Text("暂无最近连接记录")
                                .font(.subheadline.weight(.medium))
                                .foregroundStyle(qTextSecondary)
                        }
                        .frame(maxWidth: .infinity, maxHeight: .infinity)
                        .background(qBgCanvas)
                    } else {
                        List {
                            Section("点击快速连接（左滑删除）") {
                                ForEach(recentItems) { item in
                                    Button {
                                        partnerId = item.deviceId
                                        assistCode = item.assistCode ?? ""
                                        showRecentSheet = false
                                        onConnectPartner(item.deviceId, item.assistCode ?? "")
                                    } label: {
                                        HStack(spacing: 12) {
                                            Image(systemName: "desktopcomputer")
                                                .font(.system(size: 18))
                                                .foregroundStyle(qBrandBlue)
                                                .frame(width: 32, height: 32)
                                                .background(qBrandBlueSoft, in: Circle())
                                            VStack(alignment: .leading, spacing: 2) {
                                                Text(item.alias)
                                                    .font(.subheadline.weight(.semibold))
                                                    .foregroundStyle(qTextPrimary)
                                                Text(item.deviceId)
                                                    .font(.caption2.monospaced())
                                                    .foregroundStyle(qTextSecondary)
                                            }
                                            Spacer()
                                            Text("连接")
                                                .font(.caption.weight(.semibold))
                                                .foregroundStyle(qBrandBlue)
                                        }
                                        .contentShape(Rectangle())
                                    }
                                    .buttonStyle(.plain)
                                    .swipeActions(edge: .trailing, allowsFullSwipe: true) {
                                        Button(role: .destructive) {
                                            IOSRecentConnectionStore.remove(deviceId: item.deviceId)
                                            withAnimation {
                                                recentItems.removeAll { $0.deviceId == item.deviceId }
                                            }
                                        } label: {
                                            Label("删除", systemImage: "trash")
                                        }
                                    }
                                }
                            }
                        }
                        .listStyle(.insetGrouped)
                    }
                }
                .navigationTitle("最近连接")
                .navigationBarTitleDisplayMode(.inline)
                .toolbar {
                    ToolbarItem(placement: .cancellationAction) {
                        Button("关闭") { showRecentSheet = false }
                    }
                }
            }
            .presentationDetents([.medium, .large])
            .applyRoundedFont()
        }
        .sheet(isPresented: $showFavoritesSheet) {
            NavigationStack {
                Group {
                    if favorites.isEmpty {
                        VStack(spacing: 10) {
                            Image(systemName: "star")
                                .font(.system(size: 34))
                                .foregroundStyle(qTextSecondary)
                            Text("暂无收藏设备")
                                .font(.subheadline.weight(.medium))
                                .foregroundStyle(qTextSecondary)
                            Text("在设备详情页右上角点击星标即可收藏")
                                .font(.caption)
                                .foregroundStyle(qTextSecondary)
                        }
                        .frame(maxWidth: .infinity, maxHeight: .infinity)
                        .background(qBgCanvas)
                    } else {
                        List {
                            Section("已收藏设备") {
                                ForEach(favorites) { dev in
                                    Button {
                                        showFavoritesSheet = false
                                        onOpenDevice(dev)
                                    } label: {
                                        let effectiveOnline = dev.online || dev.device_id == localDeviceId
                                        HStack(spacing: 12) {
                                            OnlinePulseDot(online: effectiveOnline, size: 8)
                                            VStack(alignment: .leading, spacing: 2) {
                                                Text(dev.displayLabel)
                                                    .font(.subheadline.weight(.semibold))
                                                    .foregroundStyle(qTextPrimary)
                                                Text("ID \(dev.formattedShortId) · \(effectiveOnline ? "在线" : "离线")")
                                                    .font(.caption2.monospaced())
                                                    .foregroundStyle(qTextSecondary)
                                            }
                                            Spacer()
                                            Image(systemName: "chevron.right")
                                                .font(.caption.weight(.semibold))
                                                .foregroundStyle(qTextSecondary)
                                        }
                                        .contentShape(Rectangle())
                                    }
                                    .buttonStyle(.plain)
                                }
                            }
                        }
                        .listStyle(.insetGrouped)
                    }
                }
                .navigationTitle("收藏设备")
                .navigationBarTitleDisplayMode(.inline)
                .toolbar {
                    ToolbarItem(placement: .cancellationAction) {
                        Button("关闭") { showFavoritesSheet = false }
                    }
                }
            }
            .presentationDetents([.medium, .large])
            .applyRoundedFont()
        }
    }
}

private struct IOSProfileTab: View {
    let user: AccountUser?
    let token: String
    let displayName: String
    let username: String
    let savedBio: String
    let savedAvatar: String
    let localDeviceId: String
    @Binding var hubHttp: String
    @Binding var forceRelay: Bool
    let allowPureRelay: Bool
    let allowCfRelay: Bool
    @Binding var defaultMuted: Bool
    @Binding var keepScreenAwake: Bool
    @Binding var showHud: Bool
    @Binding var showMouseButtons: Bool
    let onAllowPureRelayChanged: (Bool) -> Void
    let onAllowCfRelayChanged: (Bool) -> Void
    let onUserUpdated: (AccountUser, String?) -> Void
    let onSavedHub: () -> Void
    let onScanQr: () -> Void
    @ObservedObject var updateManager: AppUpdateManager
    @ObservedObject var permissionsManager: SystemPermissionsManager
    @Binding var autoCheckUpdate: Bool
    var onSubPageActiveChanged: ((Bool) -> Void)? = nil
    let onToast: (String) -> Void
    let onLogout: () -> Void

    private enum ProfileSubPage: String, Identifiable {
        case account, prefs, permissions, network, gestures, storage, about
        var id: String { rawValue }
        var title: String {
            switch self {
            case .account: return "账号与安全"
            case .prefs: return "远控偏好"
            case .permissions: return "系统权限中心"
            case .network: return "网络与本机"
            case .gestures: return "操控与手势指南"
            case .storage: return "缓存与存储管理"
            case .about: return "关于 Qlink"
            }
        }
    }

    @State private var activeSubPage: ProfileSubPage? = nil
    @State private var subPageDragOffset: CGFloat = 0
    @State private var serverDraft = ""
    @State private var displayDraft = ""
    @State private var bindChannel: String? = nil
    @State private var bindTarget = ""
    @State private var bindCode = ""
    @State private var bindCooldown = 0
    @State private var pwOpen = false
    @State private var curPw = ""
    @State private var newPw = ""
    @State private var serverOpen = false
    @State private var health: HubHealth?
    @State private var busy = false
    @State private var pureRelayBusy = false
    @State private var cfRelayBusy = false
    @State private var showPersonalInfoSheet = false
    @State private var editingPersonalInfo = false
    @State private var bioDraft = ""
    @State private var avatarDraft = ""
    @State private var profileSheetError: String? = nil
    @State private var cacheSizeText = "计算中..."
    @State private var showLogoutConfirm = false
    @State private var showLogoutAllConfirm = false
    @State private var aboutLegalDoc: IOSLegalDocKind? = nil

    // 2FA (TOTP + Recovery Codes) state
    @State private var totpPanelOpen = false
    @State private var totpSetupResult: TotpSetupResult? = nil
    @State private var totpCodeInput = ""
    @State private var totpActionMode: String = "" // "disable" | "regen"
    @State private var recoveryCodesToShow: [String] = []
    @State private var showRecoveryCodesSheet = false

    @AppStorage("qlink.sec.clip") private var prefClipboardSync = false
    @AppStorage("qlink.bg.graceSec") private var bgGraceSec = 180
    @AppStorage("qlink.bg.autoPip") private var bgAutoPip = false
    private let avatarPresets = ["", "🚀", "💻", "🎮", "⚡", "🌟", "🦊", "🐱", "🎨"]

    private var effectiveBio: String { user?.bio ?? savedBio }
    private var effectiveAvatar: String { user?.avatar ?? savedAvatar }

    private var securityEmailOk: Bool { user?.email_verified == true }
    private var securityPasswordOk: Bool { user?.has_password == true }
    private var securityTotpOk: Bool { user?.totp_enabled == true }
    private var securityScore: Int {
        (securityEmailOk ? 1 : 0) + (securityPasswordOk ? 1 : 0) + (securityTotpOk ? 1 : 0)
    }
    private var securityLevelInfo: (label: String, color: Color, summary: String) {
        switch securityScore {
        case 3: return ("高", Color(red: 0.08, green: 0.56, blue: 0.28), "账号已启用全部核心安全防护")
        case 2: return ("中", Color(red: 0.88, green: 0.50, blue: 0.08), "建议开启两步验证以获得更高保护")
        default: return ("低", Color(red: 0.82, green: 0.22, blue: 0.20), "建议绑定邮箱、设置密码并开启两步验证")
        }
    }

    private func generateQrCodeImage(from text: String) -> UIImage? {
        guard let data = text.data(using: .utf8),
              let filter = CIFilter(name: "CIQRCodeGenerator") else { return nil }
        filter.setValue(data, forKey: "inputMessage")
        filter.setValue("M", forKey: "inputCorrectionLevel")
        guard let output = filter.outputImage else { return nil }
        let scaled = output.transformed(by: CGAffineTransform(scaleX: 8, y: 8))
        let context = CIContext()
        guard let cgImg = context.createCGImage(scaled, from: scaled.extent) else { return nil }
        return UIImage(cgImage: cgImg)
    }

    private func refreshCurrentUserFromHub() async {
        if let fresh = try? await HubAccountClient.me(hubHttp: hubHttp, token: token) {
            onUserUpdated(fresh, nil)
        }
    }

    private func computeCacheSize() {
        DispatchQueue.global(qos: .utility).async {
            let fm = FileManager.default
            let tmp = fm.temporaryDirectory
            var total: UInt64 = 0
            if let enumerator = fm.enumerator(at: tmp, includingPropertiesForKeys: [.fileSizeKey], options: [.skipsHiddenFiles]) {
                for case let url as URL in enumerator {
                    if let sz = try? url.resourceValues(forKeys: [.fileSizeKey]).fileSize {
                        total += UInt64(max(0, sz))
                    }
                }
            }
            let mb = Double(total) / (1024.0 * 1024.0)
            let formatted = mb < 0.1 ? "0.0 MB" : String(format: "%.1f MB", mb)
            DispatchQueue.main.async {
                cacheSizeText = formatted
            }
        }
    }

    private func clearTempCache() {
        DispatchQueue.global(qos: .userInitiated).async {
            let fm = FileManager.default
            let tmp = fm.temporaryDirectory
            if let items = try? fm.contentsOfDirectory(at: tmp, includingPropertiesForKeys: nil) {
                for item in items {
                    try? fm.removeItem(at: item)
                }
            }
            DispatchQueue.main.async {
                cacheSizeText = "0.0 MB"
                UIImpactFeedbackGenerator(style: .light).impactOccurred()
                onToast("已清理临时缓存")
            }
        }
    }

    var body: some View {
        ZStack {
            profileMainView
                .allowsHitTesting(activeSubPage == nil)
                .opacity(activeSubPage == nil ? 1 : max(0.35, min(1, 0.35 + (subPageDragOffset / 320.0) * 0.65)))
                .offset(x: activeSubPage == nil ? 0 : min(0, -28 + (subPageDragOffset / 320.0) * 28))

            if let page = activeSubPage {
                profileSubPageView(page)
                    .background(qBgCanvas.ignoresSafeArea())
                    .toolbar(.hidden, for: .tabBar)
                    .edgeSwipeBack(onProgress: { p in
                        subPageDragOffset = p * 320.0
                    }) {
                        activeSubPage = nil
                        subPageDragOffset = 0
                    }
                    .transition(.move(edge: .trailing))
            }
        }
        .toolbar(activeSubPage == nil ? .visible : .hidden, for: .tabBar)
        .animation(.spring(response: 0.30, dampingFraction: 0.88), value: activeSubPage)
        .onChange(of: activeSubPage) { nextPage in
            onSubPageActiveChanged?(nextPage != nil)
        }
        .onAppear {
            serverDraft = hubHttp
            bgGraceSec = RemoteSessionStore.sanitizeBgGraceDuration(bgGraceSec)
            onSubPageActiveChanged?(activeSubPage != nil)
            computeCacheSize()
        }
        .onDisappear {
            onSubPageActiveChanged?(false)
        }
        .confirmationDialog("确认退出当前账号？", isPresented: $showLogoutConfirm, titleVisibility: .visible) {
            Button("退出登录", role: .destructive, action: onLogout)
            Button("取消", role: .cancel) {}
        } message: {
            Text("退出后需要重新登录账号才能访问设备列表与远程协助。")
        }
        .alert("确认下线全部登录设备？", isPresented: $showLogoutAllConfirm) {
            Button("取消", role: .cancel) {}
            Button("确认下线", role: .destructive) {
                Task {
                    do {
                        try await HubAccountClient.logoutAll(hubHttp: hubHttp, token: token)
                        onLogout()
                        onToast("已下线全部设备")
                    } catch {
                        onToast(error.localizedDescription)
                    }
                }
            }
        } message: {
            Text("此操作将立即注销当前账号在所有电脑与手机上的登录态，本机也将退出登录。")
        }
        .sheet(isPresented: $showRecoveryCodesSheet) {
            NavigationStack {
                ScrollView(showsIndicators: false) {
                    VStack(alignment: .leading, spacing: 16) {
                        HStack(spacing: 10) {
                            Image(systemName: "key.fill")
                                .font(.system(size: 18))
                                .foregroundStyle(Color(red: 0.88, green: 0.50, blue: 0.08))
                            Text("请立即妥善保存以下 8 个一次性恢复码，每个恢复码仅可使用一次。丢失验证器时可用于紧急登录。")
                                .font(.footnote)
                                .foregroundStyle(qTextSecondary)
                        }
                        .padding(14)
                        .background(Color.orange.opacity(0.10), in: RoundedRectangle(cornerRadius: 14, style: .continuous))

                        LazyVGrid(columns: [GridItem(.flexible(), spacing: 10), GridItem(.flexible(), spacing: 10)], spacing: 10) {
                            ForEach(recoveryCodesToShow, id: \.self) { code in
                                Text(code)
                                    .font(.system(size: 15, weight: .semibold, design: .monospaced))
                                    .foregroundStyle(qTextPrimary)
                                    .frame(maxWidth: .infinity)
                                    .padding(.vertical, 12)
                                    .background(Color.white, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                                    .overlay(
                                        RoundedRectangle(cornerRadius: 12, style: .continuous)
                                            .strokeBorder(Color.black.opacity(0.08), lineWidth: 0.8)
                                    )
                            }
                        }

                        Button {
                            UIPasteboard.general.string = recoveryCodesToShow.joined(separator: "\n")
                            UIImpactFeedbackGenerator(style: .light).impactOccurred()
                            onToast("已复制全部恢复码")
                        } label: {
                            Label("一键复制全部恢复码", systemImage: "doc.on.doc")
                                .font(.subheadline.weight(.semibold))
                                .foregroundStyle(qBrandBlue)
                                .frame(maxWidth: .infinity)
                                .frame(height: 46)
                                .background(qBrandBlueSoft, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
                        }
                        .buttonStyle(AppleSpringButtonStyle())

                        Button {
                            showRecoveryCodesSheet = false
                        } label: {
                            Text("我已妥善保存")
                                .font(.subheadline.weight(.semibold))
                                .foregroundStyle(.white)
                                .frame(maxWidth: .infinity)
                                .frame(height: 46)
                                .background(qBrandBlue, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
                        }
                        .buttonStyle(AppleSpringButtonStyle())
                    }
                    .padding(18)
                }
                .background(qBgCanvas.ignoresSafeArea())
                .navigationTitle("两步验证恢复码")
                .navigationBarTitleDisplayMode(.inline)
            }
            .presentationDetents([.medium, .large])
            .applyRoundedFont()
        }
        .sheet(isPresented: $showPersonalInfoSheet) {
            NavigationStack {
                List {
                    // Avatar & Header
                    Section {
                        VStack(spacing: 10) {
                            ZStack {
                                Circle()
                                    .fill(LinearGradient(colors: [qBrandBlue, Color.indigo], startPoint: .topLeading, endPoint: .bottomTrailing))
                                    .frame(width: 72, height: 72)
                                if !avatarDraft.isEmpty {
                                    Text(avatarDraft).font(.system(size: 34))
                                } else {
                                    Text(String((displayDraft.isEmpty ? displayName : displayDraft).prefix(1)).uppercased())
                                        .font(.system(size: 28, weight: .bold))
                                        .foregroundStyle(.white)
                                }
                            }
                            Text(displayDraft.isEmpty ? (displayName.isEmpty ? "Qlink" : displayName) : displayDraft)
                                .font(.title3.weight(.bold))
                                .foregroundStyle(qTextPrimary)
                            Text(user?.isAdminAccount == true ? "系统管理员" : "个人用户")
                                .font(.caption.weight(.semibold))
                                .foregroundStyle(user?.isAdminAccount == true ? qBrandBlue : qTextSecondary)
                                .padding(.horizontal, 10)
                                .padding(.vertical, 4)
                                .background(
                                    (user?.isAdminAccount == true ? qBrandBlueSoft : Color(white: 0.93)),
                                    in: Capsule()
                                )
                        }
                        .frame(maxWidth: .infinity)
                        .padding(.vertical, 8)
                    }
                    .listRowBackground(Color.clear)

                    if let err = profileSheetError, !err.isEmpty {
                        Section {
                            HStack(spacing: 8) {
                                Image(systemName: "exclamationmark.triangle.fill")
                                    .foregroundStyle(Color.red)
                                Text(err)
                                    .font(.footnote.weight(.medium))
                                    .foregroundStyle(Color.red)
                                    .fixedSize(horizontal: false, vertical: true)
                            }
                            .padding(.vertical, 2)
                        }
                        .listRowBackground(Color.red.opacity(0.08))
                    }

                    if editingPersonalInfo {
                        Section("选择头像图标") {
                            ScrollView(.horizontal, showsIndicators: false) {
                                HStack(spacing: 10) {
                                    ForEach(avatarPresets, id: \.self) { em in
                                        let active = avatarDraft == em
                                        Button {
                                            avatarDraft = em
                                        } label: {
                                            ZStack {
                                                Circle()
                                                    .fill(active ? qBrandBlueSoft : Color(white: 0.95))
                                                    .overlay(
                                                        Circle().strokeBorder(active ? qBrandBlue : Color.clear, lineWidth: 2)
                                                    )
                                                Text(em.isEmpty ? "字" : em)
                                                    .font(.system(size: em.isEmpty ? 14 : 20, weight: .semibold))
                                                    .foregroundStyle(qTextPrimary)
                                            }
                                            .frame(width: 42, height: 42)
                                        }
                                        .buttonStyle(.plain)
                                    }
                                }
                                .padding(.vertical, 4)
                            }
                        }

                        Section("基本资料") {
                            HStack {
                                Text("昵称").foregroundStyle(qTextSecondary).frame(width: 68, alignment: .leading)
                                TextField("输入昵称 (1~32 字符)", text: $displayDraft)
                            }
                            HStack {
                                Text("个性签名").foregroundStyle(qTextSecondary).frame(width: 68, alignment: .leading)
                                TextField("介绍一下自己（可选）", text: $bioDraft)
                            }
                        }

                        Section {
                            Button {
                                let name = displayDraft.trimmingCharacters(in: .whitespacesAndNewlines)
                                guard !name.isEmpty else {
                                    profileSheetError = "昵称不能为空"
                                    return
                                }
                                profileSheetError = nil
                                busy = true
                                Task {
                                    do {
                                        let u = try await HubAccountClient.updateProfile(
                                            hubHttp: hubHttp,
                                            token: token,
                                            displayName: name,
                                            bio: bioDraft,
                                            avatar: avatarDraft
                                        )
                                        onUserUpdated(u, nil)
                                        editingPersonalInfo = false
                                        showPersonalInfoSheet = false
                                        onToast("个人信息已更新")
                                    } catch {
                                        profileSheetError = error.localizedDescription
                                    }
                                    busy = false
                                }
                            } label: {
                                HStack {
                                    Spacer()
                                    if busy {
                                        ProgressView().tint(.white).padding(.trailing, 4)
                                    }
                                    Text("保存修改").fontWeight(.semibold)
                                    Spacer()
                                }
                                .foregroundStyle(.white)
                            }
                            .disabled(busy || displayDraft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                            .listRowBackground(qBrandBlue)
                        }
                    } else {
                        Section("个人信息") {
                            HStack {
                                Text("昵称").foregroundStyle(qTextSecondary)
                                Spacer()
                                Text(displayName.isEmpty ? username : displayName).foregroundStyle(qTextPrimary)
                            }
                            HStack {
                                Text("账号").foregroundStyle(qTextSecondary)
                                Spacer()
                                Text(username).foregroundStyle(qTextPrimary)
                            }
                            HStack {
                                Text("绑定邮箱").foregroundStyle(qTextSecondary)
                                Spacer()
                                Text(user?.email?.isEmpty == false ? user!.email! : "未绑定").foregroundStyle(qTextPrimary)
                            }
                            HStack {
                                Text("个性签名").foregroundStyle(qTextSecondary)
                                Spacer()
                                Text(!effectiveBio.isEmpty ? effectiveBio : "未设置")
                                    .foregroundStyle(qTextSecondary)
                                    .multilineTextAlignment(.trailing)
                            }
                        }
                    }
                }
                .listStyle(.insetGrouped)
                .navigationTitle(editingPersonalInfo ? "编辑个人信息" : "个人信息")
                .navigationBarTitleDisplayMode(.inline)
                .toolbar {
                    ToolbarItem(placement: .cancellationAction) {
                        Button(editingPersonalInfo ? "取消" : "关闭") {
                            profileSheetError = nil
                            if editingPersonalInfo {
                                displayDraft = displayName
                                bioDraft = effectiveBio
                                avatarDraft = effectiveAvatar
                                withAnimation { editingPersonalInfo = false }
                            } else {
                                showPersonalInfoSheet = false
                            }
                        }
                    }
                    if !editingPersonalInfo {
                        ToolbarItem(placement: .confirmationAction) {
                            Button("编辑") {
                                profileSheetError = nil
                                withAnimation { editingPersonalInfo = true }
                            }
                            .fontWeight(.semibold)
                        }
                    }
                }
            }
            .presentationDetents([.large])
            .applyRoundedFont()
        }
        .task(id: bindCooldown) {
            if bindCooldown > 0 {
                try? await Task.sleep(nanoseconds: 1_000_000_000)
                bindCooldown = max(0, bindCooldown - 1)
            }
        }
    }

    private var profileMainView: some View {
        GeometryReader { geo in
            let w = geo.size.width
            let isLandscape = geo.size.width > geo.size.height
            let isTwoCol = isLandscape && w >= 900
            let isWide = w >= 640
            let hPad: CGFloat = isTwoCol ? 32 : (isWide ? 24 : 18)
            let maxContentW: CGFloat = isTwoCol ? 980 : (isWide ? 700 : .infinity)

            let group1And2 = VStack(spacing: 16) {
                // Group 1: 账号与安全
                navEntryCard(
                    icon: "person.badge.shield.checkmark",
                    title: "账号与安全",
                    subtitle: "资料、邮箱、密码与两步验证",
                    trailingValue: "安全等级：\(securityLevelInfo.label)"
                ) {
                    activeSubPage = .account
                }

                // Group 2: 远控与操控 (3 balanced rows matching right column height on iPad Landscape)
                VStack(spacing: 0) {
                    navEntryRow(
                        icon: "slider.horizontal.3",
                        title: "远控偏好",
                        subtitle: "网络显示、虚拟鼠标、剪贴板与声音"
                    ) { activeSubPage = .prefs }

                    Divider().padding(.leading, 64)

                    navEntryRow(
                        icon: "hand.point.up.left",
                        title: "操控与手势指南",
                        subtitle: "单指点击、双指右键、双指缩放与滚动"
                    ) { activeSubPage = .gestures }

                    Divider().padding(.leading, 64)

                    navEntryRow(
                        icon: "qrcode.viewfinder",
                        title: "扫码授权登录",
                        subtitle: "快速扫描电脑端二维码完成安全登录"
                    ) { onScanQr() }
                }
                .clipShape(RoundedRectangle(cornerRadius: 22, style: .continuous))
                .background(
                    RoundedRectangle(cornerRadius: 22, style: .continuous)
                        .fill(Color.white)
                        .shadow(color: Color.black.opacity(0.035), radius: 10, y: 3)
                )
            }

            let group3And4 = VStack(spacing: 16) {
                // Group 3: 网络与本机
                navEntryCard(
                    icon: "globe",
                    title: "网络与本机",
                    subtitle: health != nil ? "节点在线 · \(health!.latencyMs) ms" : "服务器节点、中转与设备标识"
                ) {
                    activeSubPage = .network
                }

                // Group 4: 通用与关于
                VStack(spacing: 0) {
                    navEntryRow(
                        icon: "checkmark.shield",
                        title: "系统权限中心",
                        subtitle: "本地网络、麦克风、相机、面容 ID 与剪贴板",
                        trailingValue: permissionsManager.hasAnyDeniedPermission ? "有未开启项" : "查看状态"
                    ) { activeSubPage = .permissions }

                    Divider().padding(.leading, 64)

                    navEntryRow(
                        icon: "internaldrive",
                        title: "缓存与存储管理",
                        subtitle: "临时下载与运行缓存",
                        trailingValue: cacheSizeText
                    ) { activeSubPage = .storage }

                    Divider().padding(.leading, 64)

                    navEntryRow(
                        icon: "info.circle",
                        title: "关于 Qlink",
                        subtitle: "端到端加密 · QUIC + RS-FEC 低延迟引擎",
                        trailingValue: "v\(((Bundle.main.infoDictionary?["QlinkFullVersion"] as? String)?.trimmingCharacters(in: .whitespacesAndNewlines)).flatMap { $0.isEmpty ? nil : $0 } ?? (Bundle.main.infoDictionary?["CFBundleShortVersionString"] as? String) ?? "2.3.1")"
                    ) { activeSubPage = .about }
                }
                .clipShape(RoundedRectangle(cornerRadius: 22, style: .continuous))
                .background(
                    RoundedRectangle(cornerRadius: 22, style: .continuous)
                        .fill(Color.white)
                        .shadow(color: Color.black.opacity(0.035), radius: 10, y: 3)
                )
            }

            ScrollView(showsIndicators: false) {
                VStack(spacing: 16) {
                    // Centered Hero Avatar + Name + Bio/Username + Role Badge
                    VStack(spacing: 10) {
                        Button {
                            displayDraft = displayName
                            bioDraft = effectiveBio
                            avatarDraft = effectiveAvatar
                            profileSheetError = nil
                            editingPersonalInfo = false
                            showPersonalInfoSheet = true
                        } label: {
                            ZStack {
                                Circle()
                                    .fill(Color.white)
                                    .frame(width: 92, height: 92)
                                    .shadow(color: Color.black.opacity(0.08), radius: 14, y: 5)
                                if !effectiveAvatar.isEmpty {
                                    Text(effectiveAvatar).font(.system(size: 42))
                                } else {
                                    QlinkLogoView(size: 62)
                                }
                            }
                        }
                        .buttonStyle(AppleSpringButtonStyle())

                        Text(displayName.isEmpty ? "Qlink" : displayName)
                            .font(.system(size: 26, weight: .bold, design: .rounded))
                            .foregroundStyle(qTextPrimary)
                            .padding(.top, 2)

                        HStack(spacing: 8) {
                            Text(!effectiveBio.isEmpty ? effectiveBio : username)
                                .font(.system(size: 14))
                                .foregroundStyle(qTextSecondary)
                                .lineLimit(1)
                            Text(user?.isAdminAccount == true ? "管理员" : "个人版")
                                .font(.system(size: 11, weight: .semibold))
                                .foregroundStyle(user?.isAdminAccount == true ? Color(red: 0.25, green: 0.34, blue: 0.48) : qTextSecondary)
                                .padding(.horizontal, 8)
                                .padding(.vertical, 3)
                                .background(Color(red: 0.91, green: 0.93, blue: 0.96), in: Capsule())
                        }
                    }
                    .padding(.bottom, 6)

                    if isTwoCol {
                        HStack(alignment: .top, spacing: 18) {
                            group1And2.frame(maxWidth: .infinity)
                            group3And4.frame(maxWidth: .infinity)
                        }
                    } else {
                        group1And2
                        group3And4
                    }

                    // Independent Clean Logout Capsule Card
                    Button {
                        UIImpactFeedbackGenerator(style: .medium).impactOccurred()
                        showLogoutConfirm = true
                    } label: {
                        Text("退出登录")
                            .font(.system(size: 16, weight: .semibold))
                            .foregroundStyle(Color(red: 0.78, green: 0.22, blue: 0.20))
                            .frame(maxWidth: isTwoCol ? 420 : .infinity)
                            .frame(height: 54)
                            .background(
                                RoundedRectangle(cornerRadius: 22, style: .continuous)
                                    .fill(Color.white)
                                    .shadow(color: Color.black.opacity(0.035), radius: 10, y: 3)
                            )
                    }
                    .buttonStyle(AppleSpringButtonStyle())
                    .padding(.top, 2)
                }
                .frame(maxWidth: maxContentW)
                .padding(.horizontal, hPad)
                .padding(.top, 8)
                .padding(.bottom, 28)
                .frame(maxWidth: .infinity)
            }
            .safeAreaInset(edge: .top, spacing: 0) {
                HStack {
                    Spacer()
                    Button {
                        displayDraft = displayName
                        bioDraft = effectiveBio
                        avatarDraft = effectiveAvatar
                        profileSheetError = nil
                        editingPersonalInfo = true
                        showPersonalInfoSheet = true
                    } label: {
                        Text("编辑")
                            .font(.system(size: 14.5, weight: .medium))
                            .foregroundStyle(qTextPrimary)
                            .padding(.horizontal, 18)
                            .padding(.vertical, 7)
                            .background(
                                Capsule()
                                    .fill(Color.white)
                                    .shadow(color: Color.black.opacity(0.05), radius: 8, y: 2)
                            )
                    }
                    .buttonStyle(AppleSpringButtonStyle())
                }
                .frame(maxWidth: maxContentW)
                .padding(.horizontal, hPad)
                .padding(.top, 4)
                .padding(.bottom, 6)
                .frame(maxWidth: .infinity)
                .background(.ultraThinMaterial)
                .background(qBgCanvas.opacity(0.68))
                .overlay(alignment: .bottom) {
                    Rectangle()
                        .fill(Color.black.opacity(0.045))
                        .frame(height: 0.5)
                }
            }
        }
    }

    @ViewBuilder
    private func profileSubPageView(_ page: ProfileSubPage) -> some View {
        VStack(spacing: 0) {
            // Unified Qlink Secondary Navigation Top Bar (true centered ZStack title)
            ZStack {
                Text(page.title)
                    .font(.system(size: 17, weight: .bold, design: .rounded))
                    .foregroundStyle(qTextPrimary)
                    .lineLimit(1)
                    .padding(.horizontal, 84)

                HStack {
                    Button {
                        UIImpactFeedbackGenerator(style: .light).impactOccurred()
                        withAnimation(.spring(response: 0.28, dampingFraction: 0.88)) {
                            subPageDragOffset = 0
                            activeSubPage = nil
                        }
                    } label: {
                        HStack(spacing: 4) {
                            Image(systemName: "chevron.left")
                                .font(.system(size: 14, weight: .semibold))
                            Text("返回")
                                .font(.system(size: 15, weight: .medium))
                        }
                        .foregroundStyle(qTextPrimary)
                        .padding(.horizontal, 13)
                        .padding(.vertical, 8)
                        .background(
                            Capsule()
                                .fill(Color.white)
                                .shadow(color: Color.black.opacity(0.05), radius: 8, y: 2)
                        )
                    }
                    .buttonStyle(AppleSpringButtonStyle())

                    Spacer()
                }
            }
            .frame(maxWidth: QlinkOrientationManager.isPad ? 760 : .infinity)
            .padding(.horizontal, 18)
            .padding(.top, 8)
            .padding(.bottom, 12)
            .frame(maxWidth: .infinity)
            .background(.ultraThinMaterial)
            .background(qBgCanvas.opacity(0.75))
            .overlay(alignment: .bottom) {
                Rectangle()
                    .fill(Color.black.opacity(0.05))
                    .frame(height: 0.5)
            }
            .zIndex(2)

            ScrollView(showsIndicators: false) {
                VStack(spacing: 16) {
                    switch page {
                    case .account:
                        // Security Level Card (低/中/高 + 3 checklist items)
                        subPageCard {
                            let info = securityLevelInfo
                            VStack(alignment: .leading, spacing: 12) {
                                HStack {
                                    HStack(spacing: 8) {
                                        Image(systemName: securityScore >= 3 ? "checkmark.shield.fill" : "shield.lefthalf.filled")
                                            .font(.system(size: 18))
                                            .foregroundStyle(info.color)
                                        Text("账号安全等级")
                                            .font(.subheadline.weight(.semibold))
                                            .foregroundStyle(qTextPrimary)
                                    }
                                    Spacer()
                                    Text(info.label)
                                        .font(.caption.weight(.bold))
                                        .foregroundStyle(info.color)
                                        .padding(.horizontal, 10)
                                        .padding(.vertical, 4)
                                        .background(info.color.opacity(0.14), in: Capsule())
                                }

                                Text(info.summary)
                                    .font(.caption)
                                    .foregroundStyle(qTextSecondary)

                                HStack(spacing: 6) {
                                    ForEach(0..<3, id: \.self) { idx in
                                        Capsule()
                                            .fill(idx < securityScore ? info.color : Color.black.opacity(0.08))
                                            .frame(height: 5)
                                    }
                                }

                                Divider()

                                VStack(alignment: .leading, spacing: 8) {
                                    securityCheckItem("邮箱已绑定验证", done: securityEmailOk)
                                    securityCheckItem("已设置登录密码", done: securityPasswordOk)
                                    securityCheckItem("已开启两步验证 (2FA)", done: securityTotpOk)
                                }
                            }
                        }

                        // Single Profile Entry + Email Bind + Change Password + 2FA (TOTP)
                        subPageCard {
                            VStack(spacing: 12) {
                                Button {
                                    displayDraft = displayName
                                    bioDraft = effectiveBio
                                    avatarDraft = effectiveAvatar
                                    profileSheetError = nil
                                    editingPersonalInfo = true
                                    showPersonalInfoSheet = true
                                } label: {
                                    HStack {
                                        Text("个人资料与头像").font(.subheadline).foregroundStyle(qTextPrimary)
                                        Spacer()
                                        Text(displayName.isEmpty ? username : displayName)
                                            .font(.caption)
                                            .foregroundStyle(qTextSecondary)
                                            .lineLimit(1)
                                        Image(systemName: "chevron.right")
                                            .font(.caption2)
                                            .foregroundStyle(qTextSecondary)
                                    }
                                    .frame(maxWidth: .infinity, alignment: .leading)
                                    .contentShape(Rectangle())
                                }
                                .buttonStyle(.plain)

                                Divider()

                                Button {
                                    withAnimation(.spring(response: 0.3, dampingFraction: 0.85)) {
                                        bindChannel = bindChannel == "email" ? nil : "email"
                                        bindTarget = user?.email ?? ""
                                        bindCode = ""
                                    }
                                } label: {
                                    HStack {
                                        Text("邮箱").font(.subheadline).foregroundStyle(qTextPrimary)
                                        Spacer()
                                        Text((user?.email?.isEmpty == false) ? user!.email! : "未绑定")
                                            .font(.caption).foregroundStyle(qTextSecondary)
                                        Text((user?.email_verified == true) ? "更换" : "绑定")
                                            .font(.caption.weight(.medium)).foregroundStyle(qBrandBlue)
                                    }
                                    .frame(maxWidth: .infinity, alignment: .leading)
                                    .contentShape(Rectangle())
                                }
                                .buttonStyle(.plain)

                                if bindChannel == "email" {
                                    VStack(spacing: 8) {
                                        HStack(spacing: 8) {
                                            TextField("邮箱地址", text: $bindTarget)
                                                .textInputAutocapitalization(.never)
                                                .autocorrectionDisabled()
                                                .keyboardType(.emailAddress)
                                                .padding(10)
                                                .background(qBgCanvas, in: RoundedRectangle(cornerRadius: 10))
                                            Button(bindCooldown > 0 ? "\(bindCooldown)s" : "发码") {
                                                Task {
                                                    busy = true
                                                    defer { busy = false }
                                                    do {
                                                        _ = try await HubAccountClient.sendBindCode(hubHttp: hubHttp, token: token, target: bindTarget, channel: "email")
                                                        bindCooldown = 60
                                                        onToast("验证码已发送至邮箱")
                                                    } catch { onToast(error.localizedDescription) }
                                                }
                                            }
                                            .font(.caption.weight(.semibold))
                                            .foregroundStyle(qBrandBlue)
                                            .padding(.horizontal, 12)
                                            .padding(.vertical, 9)
                                            .background(qBrandBlueSoft, in: Capsule())
                                            .disabled(busy || bindCooldown > 0 || bindTarget.isEmpty)
                                        }
                                        HStack(spacing: 8) {
                                            TextField("6 位验证码", text: $bindCode)
                                                .keyboardType(.numberPad)
                                                .padding(10)
                                                .background(qBgCanvas, in: RoundedRectangle(cornerRadius: 10))
                                            Button("确认") {
                                                Task {
                                                    busy = true
                                                    defer { busy = false }
                                                    do {
                                                        let u = try await HubAccountClient.verifyBind(hubHttp: hubHttp, token: token, target: bindTarget, code: bindCode, channel: "email")
                                                        onUserUpdated(u, nil)
                                                        withAnimation { bindChannel = nil; bindCode = "" }
                                                        onToast("邮箱验证成功")
                                                    } catch { onToast(error.localizedDescription) }
                                                }
                                            }
                                            .font(.caption.weight(.semibold))
                                            .foregroundStyle(.white)
                                            .padding(.horizontal, 14)
                                            .padding(.vertical, 9)
                                            .background(qBrandBlue, in: Capsule())
                                            .disabled(busy || bindCode.count != 6)
                                        }
                                    }
                                }

                                Divider()

                                Button {
                                    withAnimation(.spring(response: 0.3, dampingFraction: 0.85)) { pwOpen.toggle() }
                                } label: {
                                    HStack {
                                        Text("修改密码").font(.subheadline).foregroundStyle(qTextPrimary)
                                        Spacer()
                                        Text(pwOpen ? "收起" : "设置").font(.caption.weight(.medium)).foregroundStyle(qBrandBlue)
                                    }
                                    .frame(maxWidth: .infinity, alignment: .leading)
                                    .contentShape(Rectangle())
                                }
                                .buttonStyle(.plain)

                                if pwOpen {
                                    VStack(spacing: 8) {
                                        SecureField("当前密码", text: $curPw)
                                            .padding(10)
                                            .background(qBgCanvas, in: RoundedRectangle(cornerRadius: 10))
                                        SecureField("新密码（至少 8 位）", text: $newPw)
                                            .padding(10)
                                            .background(qBgCanvas, in: RoundedRectangle(cornerRadius: 10))
                                        Button("确认修改") {
                                            Task {
                                                busy = true
                                                defer { busy = false }
                                                do {
                                                    let (ntok, nusr) = try await HubAccountClient.changePassword(hubHttp: hubHttp, token: token, currentPassword: curPw, newPassword: newPw)
                                                    onUserUpdated(nusr, ntok)
                                                    curPw = ""; newPw = ""
                                                    withAnimation { pwOpen = false }
                                                    onToast("密码已修改")
                                                } catch { onToast(error.localizedDescription) }
                                            }
                                        }
                                        .font(.subheadline.weight(.semibold))
                                        .foregroundStyle(.white)
                                        .frame(maxWidth: .infinity)
                                        .frame(height: 40)
                                        .background(qBrandBlue, in: RoundedRectangle(cornerRadius: 11))
                                        .disabled(busy || curPw.isEmpty || newPw.count < 8)
                                    }
                                }

                                Divider()

                                // 2FA 两步验证 (TOTP)
                                Button {
                                    withAnimation(.spring(response: 0.3, dampingFraction: 0.85)) {
                                        totpPanelOpen.toggle()
                                        if !totpPanelOpen {
                                            totpActionMode = ""
                                            totpCodeInput = ""
                                        }
                                    }
                                } label: {
                                    HStack {
                                        Text("两步验证 (2FA)").font(.subheadline).foregroundStyle(qTextPrimary)
                                        Spacer()
                                        Text(securityTotpOk ? "已开启" : "未开启")
                                            .font(.caption.weight(.medium))
                                            .foregroundStyle(securityTotpOk ? Color(red: 0.08, green: 0.56, blue: 0.28) : qTextSecondary)
                                        Text(totpPanelOpen ? "收起" : (securityTotpOk ? "管理" : "开启"))
                                            .font(.caption.weight(.medium))
                                            .foregroundStyle(qBrandBlue)
                                    }
                                    .frame(maxWidth: .infinity, alignment: .leading)
                                    .contentShape(Rectangle())
                                }
                                .buttonStyle(.plain)

                                if totpPanelOpen {
                                    VStack(alignment: .leading, spacing: 10) {
                                        if !securityTotpOk {
                                            if let setup = totpSetupResult {
                                                Text("使用验证器 App（Google Authenticator / Apple 密码等）扫描二维码或复制密钥，再输入 6 位动态码完成绑定：")
                                                    .font(.caption)
                                                    .foregroundStyle(qTextSecondary)

                                                if let qrImg = generateQrCodeImage(from: setup.otpauth_uri) {
                                                    HStack {
                                                        Spacer()
                                                        Image(uiImage: qrImg)
                                                            .interpolation(.none)
                                                            .resizable()
                                                            .scaledToFit()
                                                            .frame(width: 168, height: 168)
                                                            .padding(10)
                                                            .background(Color.white, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
                                                            .overlay(
                                                                RoundedRectangle(cornerRadius: 14, style: .continuous)
                                                                    .strokeBorder(Color.black.opacity(0.08), lineWidth: 0.8)
                                                            )
                                                        Spacer()
                                                    }
                                                }

                                                HStack(spacing: 8) {
                                                    Text(setup.secret)
                                                        .font(.system(size: 12.5, weight: .semibold, design: .monospaced))
                                                        .foregroundStyle(qTextPrimary)
                                                        .lineLimit(1)
                                                        .minimumScaleFactor(0.7)
                                                    Spacer()
                                                    Button("复制密钥") {
                                                        UIPasteboard.general.string = setup.secret
                                                        UIImpactFeedbackGenerator(style: .light).impactOccurred()
                                                        onToast("已复制 TOTP 密钥")
                                                    }
                                                    .font(.caption.weight(.semibold))
                                                    .foregroundStyle(qBrandBlue)
                                                    .padding(.horizontal, 10)
                                                    .padding(.vertical, 6)
                                                    .background(qBrandBlueSoft, in: Capsule())
                                                }
                                                .padding(10)
                                                .background(qBgCanvas, in: RoundedRectangle(cornerRadius: 10))

                                                HStack(spacing: 8) {
                                                    TextField("输入 6 位动态验证码", text: $totpCodeInput)
                                                        .keyboardType(.numberPad)
                                                        .padding(10)
                                                        .background(qBgCanvas, in: RoundedRectangle(cornerRadius: 10))
                                                    Button("验证启用") {
                                                        Task {
                                                            busy = true
                                                            defer { busy = false }
                                                            do {
                                                                let codes = try await HubAccountClient.totpConfirm(
                                                                    hubHttp: hubHttp,
                                                                    token: token,
                                                                    code: totpCodeInput
                                                                )
                                                                totpSetupResult = nil
                                                                totpCodeInput = ""
                                                                await refreshCurrentUserFromHub()
                                                                if !codes.isEmpty {
                                                                    recoveryCodesToShow = codes
                                                                    showRecoveryCodesSheet = true
                                                                }
                                                                onToast("已开启两步验证")
                                                            } catch {
                                                                onToast(error.localizedDescription)
                                                            }
                                                        }
                                                    }
                                                    .font(.caption.weight(.semibold))
                                                    .foregroundStyle(.white)
                                                    .padding(.horizontal, 14)
                                                    .padding(.vertical, 9)
                                                    .background(qBrandBlue, in: Capsule())
                                                    .disabled(busy || totpCodeInput.trimmingCharacters(in: .whitespacesAndNewlines).count < 6)
                                                }
                                            } else {
                                                Text("开启两步验证后，登录与重置密码时需提供验证器 6 位动态码或一次性恢复码，显著提升账号安全性。")
                                                    .font(.caption)
                                                    .foregroundStyle(qTextSecondary)
                                                Button("生成绑定二维码") {
                                                    Task {
                                                        busy = true
                                                        defer { busy = false }
                                                        do {
                                                            let res = try await HubAccountClient.totpSetup(hubHttp: hubHttp, token: token)
                                                            withAnimation {
                                                                totpSetupResult = res
                                                                totpCodeInput = ""
                                                            }
                                                        } catch {
                                                            onToast(error.localizedDescription)
                                                        }
                                                    }
                                                }
                                                .font(.subheadline.weight(.semibold))
                                                .foregroundStyle(.white)
                                                .frame(maxWidth: .infinity)
                                                .frame(height: 40)
                                                .background(qBrandBlue, in: RoundedRectangle(cornerRadius: 11))
                                                .disabled(busy)
                                            }
                                        } else {
                                            HStack {
                                                Text("剩余一次性恢复码")
                                                    .font(.caption)
                                                    .foregroundStyle(qTextSecondary)
                                                Spacer()
                                                Text("\(user?.recovery_codes_remaining ?? 0) 个")
                                                    .font(.caption.weight(.semibold))
                                                    .foregroundStyle(qTextPrimary)
                                            }

                                            HStack(spacing: 8) {
                                                Button("重新生成恢复码") {
                                                    withAnimation {
                                                        totpActionMode = totpActionMode == "regen" ? "" : "regen"
                                                        totpCodeInput = ""
                                                    }
                                                }
                                                .font(.caption.weight(.semibold))
                                                .foregroundStyle(qBrandBlue)
                                                .frame(maxWidth: .infinity)
                                                .padding(.vertical, 9)
                                                .background(qBrandBlueSoft, in: RoundedRectangle(cornerRadius: 10))

                                                Button("关闭两步验证") {
                                                    withAnimation {
                                                        totpActionMode = totpActionMode == "disable" ? "" : "disable"
                                                        totpCodeInput = ""
                                                    }
                                                }
                                                .font(.caption.weight(.semibold))
                                                .foregroundStyle(Color.red)
                                                .frame(maxWidth: .infinity)
                                                .padding(.vertical, 9)
                                                .background(Color.red.opacity(0.10), in: RoundedRectangle(cornerRadius: 10))
                                            }

                                            if !totpActionMode.isEmpty {
                                                HStack(spacing: 8) {
                                                    TextField(
                                                        totpActionMode == "disable" ? "6 位动态码或恢复码" : "输入 6 位动态验证码",
                                                        text: $totpCodeInput
                                                    )
                                                    .textInputAutocapitalization(.characters)
                                                    .autocorrectionDisabled()
                                                    .keyboardType(.asciiCapable)
                                                    .padding(10)
                                                    .background(qBgCanvas, in: RoundedRectangle(cornerRadius: 10))

                                                    Button(totpActionMode == "disable" ? "确认关闭" : "确认生成") {
                                                        let mode = totpActionMode
                                                        Task {
                                                            busy = true
                                                            defer { busy = false }
                                                            do {
                                                                if mode == "disable" {
                                                                    try await HubAccountClient.totpDisable(
                                                                        hubHttp: hubHttp,
                                                                        token: token,
                                                                        code: totpCodeInput
                                                                    )
                                                                    totpActionMode = ""
                                                                    totpCodeInput = ""
                                                                    totpSetupResult = nil
                                                                    await refreshCurrentUserFromHub()
                                                                    onToast("已关闭两步验证")
                                                                } else {
                                                                    let codes = try await HubAccountClient.totpRegenerateRecoveryCodes(
                                                                        hubHttp: hubHttp,
                                                                        token: token,
                                                                        code: totpCodeInput
                                                                    )
                                                                    totpActionMode = ""
                                                                    totpCodeInput = ""
                                                                    await refreshCurrentUserFromHub()
                                                                    if !codes.isEmpty {
                                                                        recoveryCodesToShow = codes
                                                                        showRecoveryCodesSheet = true
                                                                    }
                                                                    onToast("已重新生成 8 个恢复码")
                                                                }
                                                            } catch {
                                                                onToast(error.localizedDescription)
                                                            }
                                                        }
                                                    }
                                                    .font(.caption.weight(.semibold))
                                                    .foregroundStyle(.white)
                                                    .padding(.horizontal, 14)
                                                    .padding(.vertical, 9)
                                                    .background(totpActionMode == "disable" ? Color.red : qBrandBlue, in: Capsule())
                                                    .disabled(busy || totpCodeInput.trimmingCharacters(in: .whitespacesAndNewlines).count < 6)
                                                }
                                            }
                                        }
                                    }
                                    .padding(.top, 4)
                                }
                            }
                        }

                        subPageCard {
                            Button {
                                showLogoutAllConfirm = true
                            } label: {
                                HStack {
                                    Text("下线全部登录设备").font(.subheadline.weight(.medium)).foregroundStyle(Color.red)
                                    Spacer()
                                    Image(systemName: "chevron.right").font(.caption2).foregroundStyle(qTextSecondary)
                                }
                                .frame(maxWidth: .infinity, alignment: .leading)
                                .contentShape(Rectangle())
                            }
                            .buttonStyle(.plain)
                        }

                    case .prefs:
                        subPageCard {
                            VStack(spacing: 12) {
                                Toggle("显示详细网络状态", isOn: $showHud).font(.subheadline).tint(qBrandBlue)
                                Divider()
                                Toggle("显示鼠标按键", isOn: $showMouseButtons).font(.subheadline).tint(qBrandBlue)
                                Divider()
                                Toggle("默认静音进入", isOn: $defaultMuted).font(.subheadline).tint(qBrandBlue)
                                Divider()
                                Toggle("双向剪贴板同步", isOn: $prefClipboardSync).font(.subheadline).tint(qBrandBlue)
                                Divider()
                                Toggle("保持屏幕常亮", isOn: $keepScreenAwake).font(.subheadline).tint(qBrandBlue)
                            }
                        }

                        subPageCard {
                            VStack(alignment: .leading, spacing: 12) {
                                HStack {
                                    Text("后台保活时长")
                                        .font(.subheadline)
                                        .foregroundStyle(qTextPrimary)
                                    Spacer()
                                    Picker("后台保活时长", selection: $bgGraceSec) {
                                        Text("30 秒").tag(30)
                                        Text("1 分钟").tag(60)
                                        Text("3 分钟").tag(180)
                                        Text("5 分钟").tag(300)
                                    }
                                    .pickerStyle(.menu)
                                    .tint(qBrandBlue)
                                }
                                Divider()
                                Toggle(isOn: $bgAutoPip) {
                                    Text("退后台自动切小窗")
                                        .font(.subheadline)
                                        .foregroundStyle(qTextPrimary)
                                }
                                .tint(qBrandBlue)
                            }
                        }

                    case .permissions:
                        subPageCard {
                            VStack(alignment: .leading, spacing: 14) {
                                permissionCenterRow(
                                    icon: "network",
                                    title: "本地网络",
                                    subtitle: "用于局域网设备发现、WoL 唤醒与超低延迟局域网直连",
                                    badgeText: permissionsManager.isProbingLocalNetwork ? "检测中..." : permissionsManager.localNetworkStatus.label,
                                    badgeTextColor: permissionsManager.localNetworkStatus.badgeTextColor,
                                    badgeFillColor: permissionsManager.localNetworkStatus.badgeFillColor,
                                    actionTitle: permissionsManager.localNetworkStatus == .denied
                                        ? "前往设置"
                                        : (permissionsManager.localNetworkStatus == .granted ? "重新检测" : "检测/授权"),
                                    actionDisabled: permissionsManager.isProbingLocalNetwork
                                ) {
                                    if permissionsManager.localNetworkStatus == .denied {
                                        SystemPermissionsManager.openAppSettings()
                                    } else {
                                        permissionsManager.probeLocalNetwork(force: true)
                                    }
                                }

                                Divider()

                                permissionCenterRow(
                                    icon: "mic.fill",
                                    title: "麦克风",
                                    subtitle: "仅主动开启远程语音传声时使用，退出会话后立即释放",
                                    badgeText: permissionsManager.microphoneStatus.label,
                                    badgeTextColor: permissionsManager.microphoneStatus.badgeTextColor,
                                    badgeFillColor: permissionsManager.microphoneStatus.badgeFillColor,
                                    actionTitle: permissionsManager.microphoneStatus == .notDetermined
                                        ? "申请权限"
                                        : (permissionsManager.microphoneStatus == .granted ? nil : "前往设置")
                                ) {
                                    permissionsManager.requestMicrophonePermission()
                                }

                                Divider()

                                permissionCenterRow(
                                    icon: "camera.fill",
                                    title: "相机",
                                    subtitle: "仅在扫描电脑端登录二维码时按需调用",
                                    badgeText: permissionsManager.cameraStatus.label,
                                    badgeTextColor: permissionsManager.cameraStatus.badgeTextColor,
                                    badgeFillColor: permissionsManager.cameraStatus.badgeFillColor,
                                    actionTitle: permissionsManager.cameraStatus == .notDetermined
                                        ? "申请权限"
                                        : (permissionsManager.cameraStatus == .granted ? nil : "前往设置")
                                ) {
                                    permissionsManager.requestCameraPermission()
                                }

                                Divider()

                                permissionCenterRow(
                                    icon: permissionsManager.biometricsIcon,
                                    title: permissionsManager.biometricsTitle,
                                    subtitle: permissionsManager.biometricsStatus == .notDetermined
                                        ? "尚未录入，请先在系统「面容 ID 与密码」中完成录入"
                                        : "用于验证机主身份，安全解锁本机 Keychain 保存的电脑锁屏密码",
                                    badgeText: permissionsManager.biometricsStatus == .notDetermined
                                        ? "未录入"
                                        : (permissionsManager.biometricsStatus == .granted && !permissionsManager.biometricsVerifiedOnce
                                            ? "可用/待验证"
                                            : permissionsManager.biometricsStatus.label),
                                    badgeTextColor: permissionsManager.biometricsStatus.badgeTextColor,
                                    badgeFillColor: permissionsManager.biometricsStatus.badgeFillColor,
                                    actionTitle: permissionsManager.biometricsStatus == .granted
                                        ? "验证/测试"
                                        : (permissionsManager.biometricsStatus == .unavailable ? nil : "前往设置")
                                ) {
                                    if permissionsManager.biometricsStatus == .granted {
                                        let bioTitle = permissionsManager.biometricsTitle
                                        permissionsManager.requestBiometricsPermission { ok in
                                            onToast(ok ? "\(bioTitle)验证通过" : "\(bioTitle)验证未通过")
                                        }
                                    } else {
                                        SystemPermissionsManager.openAppSettings()
                                    }
                                }

                                Divider()

                                permissionCenterRow(
                                    icon: "doc.on.clipboard",
                                    title: "剪贴板说明",
                                    subtitle: permissionsManager.clipboardNote,
                                    badgeText: "系统托管",
                                    badgeTextColor: qBrandBlue,
                                    badgeFillColor: qBrandBlueSoft,
                                    actionTitle: "系统设置"
                                ) {
                                    SystemPermissionsManager.openAppSettings()
                                }
                            }
                        }
                        .onAppear {
                            permissionsManager.refreshNonIntrusiveStatuses()
                        }

                        subPageCard {
                            VStack(alignment: .leading, spacing: 10) {
                                Button {
                                    SystemPermissionsManager.openAppSettings()
                                } label: {
                                    HStack {
                                        Label("打开系统设置中的 Qlink 权限页", systemImage: "gearshape.fill")
                                            .font(.subheadline.weight(.semibold))
                                            .foregroundStyle(qBrandBlue)
                                        Spacer()
                                        Image(systemName: "arrow.up.right")
                                            .font(.caption.weight(.semibold))
                                            .foregroundStyle(qBrandBlue)
                                    }
                                    .frame(maxWidth: .infinity, alignment: .leading)
                                    .contentShape(Rectangle())
                                }
                                .buttonStyle(.plain)

                                Text("在系统设置中修改权限后返回 Qlink，以上各项权限状态将自动刷新。")
                                    .font(.caption)
                                    .foregroundStyle(qTextSecondary)
                            }
                        }

                    case .network:
                        IOSLocalNetworkDeniedBanner(permissionsManager: permissionsManager)
                        subPageCard {
                            VStack(alignment: .leading, spacing: 12) {
                                HStack {
                                    VStack(alignment: .leading, spacing: 2) {
                                        Text("服务器节点").font(.subheadline.weight(.medium)).foregroundStyle(qTextPrimary)
                                        if let health {
                                            Text("在线 · \(health.latencyMs) ms").font(.caption).foregroundStyle(Color(red: 0.08, green: 0.50, blue: 0.24))
                                        } else if user?.isAdminAccount != true {
                                            Text("官方加速节点 · P2P 优先").font(.caption).foregroundStyle(qTextSecondary)
                                        }
                                    }
                                    Spacer()
                                    Button("测速") {
                                        Task {
                                            do {
                                                let h = try await HubAccountClient.health(hubHttp: hubHttp)
                                                health = h
                                                if let allow = h.allow_pure_relay { onAllowPureRelayChanged(allow) }
                                                if let allowCf = h.allow_cf_relay { onAllowCfRelayChanged(allowCf) }
                                                onToast("节点在线，延迟 \(h.latencyMs) ms")
                                            } catch { onToast("节点连接失败") }
                                        }
                                    }
                                    .font(.caption.weight(.semibold))
                                    .foregroundStyle(qBrandBlue)
                                    .padding(.horizontal, 12)
                                    .padding(.vertical, 6)
                                    .background(qBrandBlueSoft, in: Capsule())

                                    if user?.isAdminAccount == true {
                                        Button(serverOpen ? "收起" : "编辑") {
                                            withAnimation(.spring(response: 0.3, dampingFraction: 0.85)) { serverOpen.toggle() }
                                        }
                                        .font(.caption.weight(.medium))
                                        .foregroundStyle(qTextSecondary)
                                    }
                                }

                                if serverOpen && user?.isAdminAccount == true {
                                    TextField("https://8.156.41.13", text: $serverDraft)
                                        .textInputAutocapitalization(.never)
                                        .autocorrectionDisabled()
                                        .padding(10)
                                        .background(qBgCanvas, in: RoundedRectangle(cornerRadius: 10))
                                    HStack {
                                        Button("默认") { serverDraft = HubAccountClient.defaultHubHttp }
                                            .font(.caption)
                                            .foregroundStyle(qBrandBlue)
                                        Spacer()
                                        Button("保存") {
                                            hubHttp = serverDraft.trimmingCharacters(in: .whitespacesAndNewlines)
                                            withAnimation { serverOpen = false }
                                            onSavedHub()
                                        }
                                        .font(.caption.weight(.semibold))
                                        .foregroundStyle(.white)
                                        .padding(.horizontal, 14)
                                        .padding(.vertical, 7)
                                        .background(qBrandBlue, in: Capsule())
                                    }
                                }

                                Divider()
                                let effectiveAllowRelay = health?.allow_pure_relay ?? allowPureRelay
                                HStack {
                                    VStack(alignment: .leading, spacing: 2) {
                                        Text("强制中转连接").font(.subheadline).foregroundStyle(qTextPrimary)
                                        Text(effectiveAllowRelay ? "跳过直连，全程使用服务器中转" : "中转服务维护中，暂不可用")
                                            .font(.caption2)
                                            .foregroundStyle(effectiveAllowRelay ? qTextSecondary : .orange)
                                    }
                                    Spacer()
                                    Toggle(
                                        "",
                                        isOn: Binding(
                                            get: { effectiveAllowRelay && forceRelay },
                                            set: { val in
                                                if !effectiveAllowRelay {
                                                    onToast("中转服务维护中，暂不可用")
                                                } else {
                                                    forceRelay = val
                                                }
                                            }
                                        )
                                    )
                                    .labelsHidden()
                                    .tint(qBrandBlue)
                                }

                                Divider()
                                row("本机名称", UIDevice.current.name)
                                Divider()
                                Button {
                                    if !localDeviceId.isEmpty {
                                        UIPasteboard.general.string = localDeviceId
                                        UIImpactFeedbackGenerator(style: .light).impactOccurred()
                                        onToast("已复制设备标识")
                                    }
                                } label: {
                                    row("设备标识", localDeviceId.isEmpty ? "---" : localDeviceId)
                                        .frame(maxWidth: .infinity, alignment: .leading)
                                        .contentShape(Rectangle())
                                }
                                .buttonStyle(.plain)
                            }
                        }

                        if user?.isAdminAccount == true {
                            VStack(alignment: .leading, spacing: 6) {
                                Text("管理员")
                                    .font(.caption.weight(.semibold))
                                    .foregroundStyle(qTextSecondary)
                                    .padding(.horizontal, 6)
                                subPageCard {
                                    VStack(alignment: .leading, spacing: 12) {
                                        HStack {
                                            Text("阿里中转").font(.subheadline).foregroundStyle(qTextPrimary)
                                            Spacer()
                                            Toggle(
                                                "",
                                                isOn: Binding(
                                                    get: { health?.allow_pure_relay ?? allowPureRelay },
                                                    set: { target in
                                                        guard !pureRelayBusy, !token.isEmpty else { return }
                                                        pureRelayBusy = true
                                                        Task { @MainActor in
                                                            defer { pureRelayBusy = false }
                                                            do {
                                                                let res = try await HubAccountClient.setRelayPolicy(
                                                                    hubHttp: hubHttp,
                                                                    token: token,
                                                                    allowPureRelay: target
                                                                )
                                                                let nextAllow = res.allow_pure_relay
                                                                onAllowPureRelayChanged(nextAllow)
                                                                health?.allow_pure_relay = nextAllow
                                                                onToast(nextAllow ? "已开启阿里中转" : "已关闭阿里中转")
                                                            } catch {
                                                                onToast(error.localizedDescription)
                                                            }
                                                        }
                                                    }
                                                )
                                            )
                                            .labelsHidden()
                                            .tint(qBrandBlue)
                                            .accessibilityLabel("阿里中转")
                                            .disabled(pureRelayBusy)
                                        }

                                        Divider()

                                        HStack {
                                            Text("边缘中转").font(.subheadline).foregroundStyle(qTextPrimary)
                                            Spacer()
                                            Toggle(
                                                "",
                                                isOn: Binding(
                                                    get: { health?.allow_cf_relay ?? allowCfRelay },
                                                    set: { target in
                                                        guard !cfRelayBusy, !token.isEmpty else { return }
                                                        cfRelayBusy = true
                                                        Task { @MainActor in
                                                            defer { cfRelayBusy = false }
                                                            do {
                                                                let res = try await HubAccountClient.setRelayPolicy(
                                                                    hubHttp: hubHttp,
                                                                    token: token,
                                                                    allowCfRelay: target
                                                                )
                                                                let nextAllow = res.allow_cf_relay
                                                                onAllowCfRelayChanged(nextAllow)
                                                                health?.allow_cf_relay = nextAllow
                                                                onToast(nextAllow ? "已开启边缘中转" : "已关闭边缘中转")
                                                            } catch {
                                                                onToast(error.localizedDescription)
                                                            }
                                                        }
                                                    }
                                                )
                                            )
                                            .labelsHidden()
                                            .tint(qBrandBlue)
                                            .accessibilityLabel("边缘中转")
                                            .disabled(cfRelayBusy)
                                        }
                                    }
                                }
                            }
                        }

                    case .gestures:
                        subPageCard {
                            VStack(alignment: .leading, spacing: 11) {
                                Text("屏幕触控模式（手机直触）")
                                    .font(.caption.weight(.bold))
                                    .foregroundStyle(qBrandBlue)
                                row("单指轻点", "定点左键单击")
                                Divider()
                                row("单指滑动", "惯性滚动页面（放大后平移视野）")
                                Divider()
                                row("双击按住拖拽", "左键拖拽窗口或框选文字")
                                Divider()
                                row("单指长按", "左键拖动窗口或框选（可在抽屉切换为右键）")
                                Divider()
                                row("双指轻点", "切换精准微调光标 / 返回直触")
                                Divider()
                                row("双指捏合 / 滑动", "画面缩放 / 放大后双指平移画面")
                                Divider()
                                row("三指长按", "在触点中心触发右键菜单")
                                Divider()
                                row("三指轻点", "唤出或收起虚拟鼠标")
                                Divider()
                                row("平板触控模式", "原生多点触控直通 Windows（最高 5 指）")
                            }
                        }

                        subPageCard {
                            VStack(alignment: .leading, spacing: 11) {
                                Text("鼠标指针模式（触控板）")
                                    .font(.caption.weight(.bold))
                                    .foregroundStyle(qBrandBlue)
                                row("单指移动 / 轻点", "移动指针 / 左键单击")
                                Divider()
                                row("双击按住拖拽", "左键拖拽或框选")
                                Divider()
                                row("双指轻点", "鼠标右键菜单")
                                Divider()
                                row("三指轻点", "鼠标中键单击")
                                Divider()
                                row("双指滑动 / 捏合", "页面滚轮 / 画面缩放")
                                Divider()
                                row("悬浮鼠标按键", "短按点击 · 长按移位 · 配画布手指框选")
                            }
                        }

                    case .storage:
                        subPageCard {
                            HStack {
                                VStack(alignment: .leading, spacing: 4) {
                                    Text("临时文件占用：\(cacheSizeText)")
                                        .font(.subheadline.weight(.semibold))
                                        .foregroundStyle(qTextPrimary)
                                    Text("清理不会影响账号登录状态与远控偏好设置。")
                                        .font(.caption)
                                        .foregroundStyle(qTextSecondary)
                                }
                                Spacer()
                                Button("一键清理") { clearTempCache() }
                                    .font(.caption.weight(.semibold))
                                    .foregroundStyle(.white)
                                    .padding(.horizontal, 14)
                                    .padding(.vertical, 8)
                                    .background(qBrandBlue, in: Capsule())
                            }
                        }

                    case .about:
                        subPageCard {
                            VStack(alignment: .leading, spacing: 11) {
                                row("客户端版本", "iOS v\(updateManager.currentVersion)")
                                Divider()
                                row("系统环境", "iOS \(UIDevice.current.systemVersion)")
                                Divider()
                                row("加密协议", "Ed25519 + TLS 1.3 QUIC")
                                Divider()
                                row("网络架构", "LAN / IPv6 / P2P 打洞 / 中转热备")
                            }
                        }

                        subPageCard {
                            VStack(alignment: .leading, spacing: 12) {
                                HStack {
                                    VStack(alignment: .leading, spacing: 4) {
                                        Text("软件更新（自签 IPA）")
                                            .font(.subheadline.weight(.semibold))
                                            .foregroundStyle(qTextPrimary)
                                        Text("自动检测新版本，支持应用内下载 IPA 分享给签名工具，或添加 AltStore / SideStore 自动更新源。")
                                            .font(.caption)
                                            .foregroundStyle(qTextSecondary)
                                    }
                                    Spacer()
                                    Button(updateManager.checking ? "检查中..." : "检查更新") {
                                        Task {
                                            await updateManager.checkForUpdate(hubHttp: hubHttp, manual: true, onToast: onToast)
                                        }
                                    }
                                    .disabled(updateManager.checking)
                                    .font(.caption.weight(.semibold))
                                    .foregroundStyle(.white)
                                    .padding(.horizontal, 14)
                                    .padding(.vertical, 8)
                                    .background(qBrandBlue, in: Capsule())
                                }

                                Divider()

                                Toggle(isOn: $autoCheckUpdate) {
                                    VStack(alignment: .leading, spacing: 2) {
                                        Text("启动时自动检查更新")
                                            .font(.subheadline)
                                            .foregroundStyle(qTextPrimary)
                                        Text("发现新版本时弹窗提示（远程控制时不打扰）")
                                            .font(.caption)
                                            .foregroundStyle(qTextSecondary)
                                    }
                                }
                                .tint(qBrandBlue)

                                Divider()

                                HStack {
                                    VStack(alignment: .leading, spacing: 2) {
                                        Text("AltStore / SideStore 自动更新源")
                                            .font(.subheadline)
                                            .foregroundStyle(qTextPrimary)
                                        Text("添加一次后，在自签工具内即可检测并一键重签升级")
                                            .font(.caption)
                                            .foregroundStyle(qTextSecondary)
                                    }
                                    Spacer()
                                    Button("复制源地址") {
                                        updateManager.copyAltStoreSource(hubHttp: hubHttp, onToast: onToast)
                                    }
                                    .font(.caption.weight(.semibold))
                                    .foregroundStyle(qBrandBlue)
                                    .padding(.horizontal, 12)
                                    .padding(.vertical, 7)
                                    .background(qBrandBlueSoft, in: Capsule())
                                }

                                Divider()

                                HStack {
                                    VStack(alignment: .leading, spacing: 2) {
                                        Text("黑匣子诊断包")
                                            .font(.subheadline.weight(.semibold))
                                            .foregroundStyle(qTextPrimary)
                                        Text("导出脱敏后的本地诊断日志压缩包，仅手动触发、零后台流量")
                                            .font(.caption)
                                            .foregroundStyle(qTextSecondary)
                                    }
                                    Spacer()
                                    Button("导出日志") {
                                        do {
                                            let url = try DevTelemetry.exportZipURL(sliceOnly: false)
                                            DevTelemetry.presentShareSheet(for: url)
                                        } catch {
                                            onToast(error.localizedDescription)
                                        }
                                    }
                                    .font(.caption.weight(.semibold))
                                    .foregroundStyle(.white)
                                    .padding(.horizontal, 12)
                                    .padding(.vertical, 7)
                                    .background(qBrandBlue, in: Capsule())
                                }

                                Divider()

                                VStack(alignment: .leading, spacing: 10) {
                                    VStack(alignment: .leading, spacing: 2) {
                                        Text("协议与隐私保护")
                                            .font(.subheadline.weight(.semibold))
                                            .foregroundStyle(qTextPrimary)
                                            .fixedSize(horizontal: false, vertical: true)
                                        Text("官方网站 qlinkapp.top · 轻连 Qlink 团队")
                                            .font(.caption)
                                            .foregroundStyle(qTextSecondary)
                                            .fixedSize(horizontal: false, vertical: true)
                                    }
                                    HStack(spacing: 10) {
                                        Button("用户协议") { aboutLegalDoc = .terms }
                                            .font(.caption.weight(.semibold))
                                            .foregroundStyle(qBrandBlue)
                                            .padding(.horizontal, 14)
                                            .padding(.vertical, 7)
                                            .background(qBrandBlueSoft, in: Capsule())
                                            .fixedSize(horizontal: true, vertical: false)
                                        Button("隐私指引") { aboutLegalDoc = .privacy }
                                            .font(.caption.weight(.semibold))
                                            .foregroundStyle(qBrandBlue)
                                            .padding(.horizontal, 14)
                                            .padding(.vertical, 7)
                                            .background(qBrandBlueSoft, in: Capsule())
                                            .fixedSize(horizontal: true, vertical: false)
                                        Spacer()
                                    }
                                }
                            }
                        }
                        .sheet(item: $aboutLegalDoc) { kind in
                            IOSLegalDocumentSheet(kind: kind) { aboutLegalDoc = nil }
                        }
                    }
                }
                .frame(maxWidth: QlinkOrientationManager.isPad ? 760 : .infinity)
                .padding(.horizontal, 18)
                .padding(.top, 10)
                .padding(.bottom, 28)
                .frame(maxWidth: .infinity)
            }
            .clipped()
        }
    }

    @ViewBuilder
    private func subPageCard<Content: View>(@ViewBuilder content: () -> Content) -> some View {
        content()
            .padding(18)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(
                RoundedRectangle(cornerRadius: 22, style: .continuous)
                    .fill(Color.white)
                    .shadow(color: Color.black.opacity(0.035), radius: 10, y: 3)
            )
    }

    @ViewBuilder
    private func navEntryCard(
        icon: String,
        title: String,
        subtitle: String? = nil,
        trailingValue: String? = nil,
        action: @escaping () -> Void
    ) -> some View {
        navEntryRow(icon: icon, title: title, subtitle: subtitle, trailingValue: trailingValue, action: action)
            .clipShape(RoundedRectangle(cornerRadius: 22, style: .continuous))
            .background(
                RoundedRectangle(cornerRadius: 22, style: .continuous)
                    .fill(Color.white)
                    .shadow(color: Color.black.opacity(0.035), radius: 10, y: 3)
            )
    }

    @ViewBuilder
    private func navEntryRow(
        icon: String,
        title: String,
        subtitle: String? = nil,
        trailingValue: String? = nil,
        action: @escaping () -> Void
    ) -> some View {
        Button {
            UIImpactFeedbackGenerator(style: .light).impactOccurred()
            action()
        } label: {
            HStack(spacing: 14) {
                Image(systemName: icon)
                    .font(.system(size: 16.5, weight: .medium))
                    .foregroundStyle(qTextPrimary)
                    .frame(width: 38, height: 38)
                    .background(Color(red: 0.94, green: 0.95, blue: 0.97), in: RoundedRectangle(cornerRadius: 11, style: .continuous))
                VStack(alignment: .leading, spacing: 2) {
                    Text(title)
                        .font(.system(size: 15.5, weight: .semibold))
                        .foregroundStyle(qTextPrimary)
                    if let sub = subtitle, !sub.isEmpty {
                        Text(sub)
                            .font(.system(size: 12.5))
                            .foregroundStyle(qTextSecondary)
                            .lineLimit(1)
                    }
                }
                Spacer(minLength: 8)
                if let val = trailingValue {
                    Text(val)
                        .font(.system(size: 13.5))
                        .foregroundStyle(qTextSecondary)
                        .lineLimit(1)
                }
                Image(systemName: "chevron.right")
                    .font(.system(size: 12.5, weight: .semibold))
                    .foregroundStyle(Color(white: 0.68))
            }
            .padding(.horizontal, 16)
            .padding(.vertical, 14)
            .frame(maxWidth: .infinity, alignment: .leading)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
    }

    private func securityCheckItem(_ title: String, done: Bool) -> some View {
        HStack(spacing: 8) {
            Image(systemName: done ? "checkmark.circle.fill" : "circle")
                .font(.system(size: 14, weight: .semibold))
                .foregroundStyle(done ? Color(red: 0.08, green: 0.56, blue: 0.28) : Color(white: 0.72))
            Text(title)
                .font(.caption)
                .foregroundStyle(done ? qTextPrimary : qTextSecondary)
            Spacer()
            Text(done ? "已完成" : "待完善")
                .font(.caption2.weight(.medium))
                .foregroundStyle(done ? Color(red: 0.08, green: 0.56, blue: 0.28) : qTextSecondary)
        }
    }

    private func permissionCenterRow(
        icon: String,
        title: String,
        subtitle: String,
        badgeText: String,
        badgeTextColor: Color,
        badgeFillColor: Color,
        actionTitle: String? = nil,
        actionDisabled: Bool = false,
        action: @escaping () -> Void
    ) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack(alignment: .center, spacing: 10) {
                Image(systemName: icon)
                    .font(.system(size: 15, weight: .semibold))
                    .foregroundStyle(qTextPrimary)
                    .frame(width: 32, height: 32)
                    .background(Color(red: 0.94, green: 0.95, blue: 0.97), in: RoundedRectangle(cornerRadius: 9, style: .continuous))
                Text(title)
                    .font(.subheadline.weight(.semibold))
                    .foregroundStyle(qTextPrimary)
                    .lineLimit(1)
                Spacer(minLength: 6)
                Text(badgeText)
                    .font(.caption2.weight(.semibold))
                    .foregroundStyle(badgeTextColor)
                    .lineLimit(1)
                    .padding(.horizontal, 9)
                    .padding(.vertical, 4)
                    .background(badgeFillColor, in: Capsule())
                    .fixedSize(horizontal: true, vertical: false)
                if let actionTitle {
                    Button(actionTitle, action: action)
                        .font(.caption.weight(.semibold))
                        .foregroundStyle(qBrandBlue)
                        .lineLimit(1)
                        .padding(.horizontal, 10)
                        .padding(.vertical, 5)
                        .background(qBrandBlueSoft, in: Capsule())
                        .buttonStyle(.plain)
                        .fixedSize(horizontal: true, vertical: false)
                        .disabled(actionDisabled)
                        .opacity(actionDisabled ? 0.5 : 1.0)
                }
            }
            Text(subtitle)
                .font(.caption)
                .foregroundStyle(qTextSecondary)
                .fixedSize(horizontal: false, vertical: true)
        }
    }

    private func row(_ k: String, _ v: String) -> some View {
        HStack {
            Text(k).font(.subheadline).foregroundStyle(qTextSecondary)
            Spacer()
            Text(v).font(.subheadline.weight(.medium)).foregroundStyle(qTextPrimary).lineLimit(1)
        }
    }
}

// MARK: - 6. iOS 26 Liquid Glass Floating Tab Bar with Single-Pass Blur & Stationary Outer Capsule
private struct IOSLiquidGlassTabBar: View {
    let activeTab: Int
    let onSelect: (Int) -> Void

    @State private var dragFraction: CGFloat? = nil
    @State private var lastDragIndex: Int? = nil
    @State private var isPressing: Bool = false
    @State private var dragStretch: CGFloat = 0

    private let items: [(Int, String, String, String)] = [
        (0, "设备", "laptopcomputer.and.iphone", "laptopcomputer.and.iphone"),
        (1, "协助", "square.grid.2x2", "square.grid.2x2.fill"),
        (2, "文件", "folder", "folder.fill"),
        (3, "我的", "person", "person.fill")
    ]

    private var clampedActive: Int {
        max(0, min(items.count - 1, activeTab))
    }

    private var visualFraction: CGFloat {
        if let f = dragFraction { return f }
        return CGFloat(clampedActive)
    }

    private var highlightedIndex: Int {
        max(0, min(items.count - 1, Int(round(visualFraction))))
    }

    var body: some View {
        let isPad = QlinkOrientationManager.isPad
        let thumbStretchX: CGFloat = isPressing ? (1.06 + min(0.08, dragStretch)) : 1.0
        let thumbStretchY: CGFloat = isPressing ? (0.93 - min(0.05, dragStretch * 0.5)) : 1.0

        GeometryReader { geo in
            let inset: CGFloat = isPad ? 5.5 : 5
            let innerW = max(1, geo.size.width - inset * 2)
            let itemW = innerW / CGFloat(items.count)

            ZStack(alignment: .leading) {
                // Single-layer luminous glass droplet lens (animates ONLY the inner thumb, keeping outer glass capsule stationary)
                Capsule()
                    .fill(
                        LinearGradient(
                            colors: [
                                Color.white.opacity(0.92),
                                Color.white.opacity(0.68),
                                qBrandBlue.opacity(0.11)
                            ],
                            startPoint: .top,
                            endPoint: .bottom
                        )
                    )
                    .overlay {
                        Capsule()
                            .strokeBorder(
                                LinearGradient(
                                    colors: [
                                        Color.white.opacity(0.98),
                                        Color.white.opacity(0.38),
                                        qBrandBlue.opacity(0.18)
                                    ],
                                    startPoint: .topLeading,
                                    endPoint: .bottomTrailing
                                ),
                                lineWidth: 1.0
                            )
                    }
                    .background(
                        Capsule()
                            .fill(Color.white.opacity(0.65))
                            .shadow(color: Color(red: 0.08, green: 0.16, blue: 0.34).opacity(0.11), radius: 7, x: 0, y: 2.5)
                    )
                    .frame(width: itemW, height: geo.size.height - inset * 2)
                    .scaleEffect(x: thumbStretchX, y: thumbStretchY)
                    .offset(x: visualFraction * itemW)
                    .animation(
                        dragFraction != nil
                            ? .interactiveSpring(response: 0.14, dampingFraction: 0.86)
                            : .spring(response: 0.32, dampingFraction: 0.68, blendDuration: 0.08),
                        value: visualFraction
                    )
                    .animation(.spring(response: 0.24, dampingFraction: 0.62), value: isPressing)

                HStack(spacing: 0) {
                    ForEach(items, id: \.0) { idx, title, icon, iconFill in
                        let selected = highlightedIndex == idx
                        Button {
                            UIImpactFeedbackGenerator(style: .light).impactOccurred()
                            onSelect(idx)
                        } label: {
                            Group {
                                if isPad {
                                    HStack(spacing: 6) {
                                        Image(systemName: selected ? iconFill : icon)
                                            .font(.system(size: 16.5, weight: selected ? .semibold : .medium))
                                            .scaleEffect(selected ? 1.07 : 1.0)
                                        Text(title)
                                            .font(.system(size: 13.5, weight: selected ? .semibold : .medium))
                                    }
                                } else {
                                    VStack(spacing: 3) {
                                        Image(systemName: selected ? iconFill : icon)
                                            .font(.system(size: 18, weight: selected ? .semibold : .medium))
                                            .scaleEffect(selected ? 1.09 : 1.0)
                                        Text(title)
                                            .font(.system(size: 10.5, weight: selected ? .semibold : .medium))
                                    }
                                }
                            }
                            .foregroundStyle(selected ? qBrandBlue : qTextPrimary.opacity(0.76))
                            .frame(width: itemW, height: geo.size.height - inset * 2)
                            .contentShape(Rectangle())
                            .animation(.spring(response: 0.26, dampingFraction: 0.62), value: selected)
                        }
                        .buttonStyle(.plain)
                    }
                }
            }
            .padding(inset)
            .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .leading)
            .contentShape(Capsule())
            .simultaneousGesture(
                DragGesture(minimumDistance: 6)
                    .onChanged { val in
                        if !isPressing {
                            isPressing = true
                        }
                        let maxIdx = CGFloat(items.count - 1)
                        let rawFrac = (val.location.x - inset - itemW * 0.5) / max(1, itemW)
                        let clampedFrac = max(0, min(maxIdx, rawFrac))
                        dragStretch = min(0.08, abs(val.predictedEndTranslation.width - val.translation.width) / 260.0)
                        dragFraction = clampedFrac

                        let snapped = max(0, min(items.count - 1, Int(round(clampedFrac))))
                        if lastDragIndex != snapped {
                            lastDragIndex = snapped
                            UIImpactFeedbackGenerator(style: .light).impactOccurred()
                        }
                    }
                    .onEnded { _ in
                        let finalFrac = dragFraction ?? CGFloat(clampedActive)
                        let chosen = max(0, min(items.count - 1, Int(round(finalFrac))))
                        dragFraction = nil
                        lastDragIndex = nil
                        isPressing = false
                        dragStretch = 0
                        if chosen != activeTab {
                            onSelect(chosen)
                        }
                    }
            )
        }
        .frame(height: isPad ? 58 : 62)
        .liquidGlassCapsule()
    }
}

private enum IOSLegalDocKind: String, Identifiable {
    case terms
    case privacy
    var id: String { rawValue }
}

private enum IOSLegalDocs {
    static let termsSections: [(String, String)] = [
        ("导言与重要提示", "欢迎使用轻连 Qlink 软件及服务。请在使用前仔细阅读本协议全部内容，重点关注合法授权边界、账号安全与免责提示。如您未满 18 周岁，请在法定监护人陪同下阅读。"),
        ("一、协议范围与生效", "本协议是您与轻连 Qlink 团队（官方站点：https://qlinkapp.top）之间就下载、注册、登录及使用轻连 Qlink 软件及相关网络服务订立的协议。勾选同意或实际使用本服务，即视为您接受本协议及《轻连 Qlink 隐私保护指引》。"),
        ("二、关于本服务", "本服务提供跨平台低延迟远程桌面音视频传输、键鼠触控与手柄输入、文件传输、远程终端与端口转发。连接遵循直连优先策略，复杂网络下可按需通过中继节点协助连通。"),
        ("三、账号安全与设备密钥", "请妥善保管账号密码、验证码、协助码及本地设备密钥。每台设备在本地独立生成 Ed25519 非对称密钥对，私钥仅存本地且不上传服务器，用于双向身份核验。"),
        ("四、合法授权与行为规范", "您承诺仅在本人合法拥有或已取得设备合法使用人明确同意的设备上启用被控与发起远程控制。严禁用于未经授权的系统入侵、信息窃取、恶意程序传播或违反国家法律法规的行为。"),
        ("五、会话安全与风险提示", "远程会话采用端到端加密机制，服务器不解密、不录制、不留存任何屏幕画面、音频或剪贴板明文。执行远程关机、重启或终端命令前请确认远端重要文件已保存。"),
        ("六、开源声明、注销与管辖", "本软件核心代码遵循 MIT 开源协议，禁止冒用官方名义分发篡改安装包。您可随时解绑设备或通过官网服务通道申请彻底注销账号（15 个工作日内完成）。本协议适用中华人民共和国法律。"),
    ]

    static let privacySections: [(String, String)] = [
        ("隐私保护摘要", "轻连 Qlink 团队遵循合法、正当、必要和诚信原则，仅收集实现远程连接与账号服务所必需的最少信息，不接入任何第三方商业广告或行为画像 SDK。"),
        ("一、我们收集和使用的信息", "1. 账号鉴权：仅收集电子邮箱及单向加盐哈希后的密码摘要（不存明文密码）。\n2. 设备与连接协商：仅处理设备唯一标识、Ed25519 公钥指纹、设备备注、系统基础参数及临时网络候选地址（协商结束后即从内存清除）。\n3. 会话内容零留存：屏幕视频、系统音频、麦克风语音、剪贴板、文件与终端数据均端到端加密传输，服务器不留存明文。\n4. 本地诊断日志：脱敏诊断日志仅存本机，绝不后台静默上传。"),
        ("二、iOS 系统权限调用说明", "• 本地网络权限：用于局域网设备发现与低延迟直连。\n• 相机权限：仅点击扫码登录时按需申请。\n• 麦克风权限：仅主动开启远程语音传声时按需申请，退出会话后立即释放。\n• 面容 ID / 触控 ID：仅在开启本机自动解锁时用于身份核验。\n• 系统文件选择器与剪贴板：仅在主动传输文件或点击粘贴按钮时通过系统托管组件访问，不申请系统相册权限。上述权限均可随时在系统设置中管理。"),
        ("三、信息存储、安全与基础设施", "账号基础数据依法存储于中国境内服务器，iOS 本地凭证采用系统 Keychain 安全存储。必要云基础设施仅提供打洞协商、轻量信令、受限网络无状态密文中继与安装包分发，不接触会话明文。"),
        ("四、您的权利与未成年人保护", "依据《个人信息保护法》，您享有查询、更正、解绑设备、撤回权限及彻底注销账号的权利。如需注销账号或隐私咨询，可通过官网（https://qlinkapp.top）服务通道联系我们，我们将在 15 个工作日内办结。未满 18 周岁请在监护人同意与指导下使用。"),
    ]
}

private struct IOSLegalDocumentSheet: View {
    let kind: IOSLegalDocKind
    let onClose: () -> Void
    @State private var current: IOSLegalDocKind

    init(kind: IOSLegalDocKind, onClose: @escaping () -> Void) {
        self.kind = kind
        self.onClose = onClose
        _current = State(initialValue: kind)
    }

    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(alignment: .leading, spacing: 14) {
                    Text("更新日期：2026 年 12 月 9 日 · 轻连 Qlink 团队")
                        .font(.caption)
                        .foregroundStyle(qTextSecondary)
                    ForEach(current == .terms ? IOSLegalDocs.termsSections : IOSLegalDocs.privacySections, id: \.0) { item in
                        VStack(alignment: .leading, spacing: 6) {
                            Text(item.0)
                                .font(.subheadline.weight(.semibold))
                                .foregroundStyle(qTextPrimary)
                            Text(item.1)
                                .font(.footnote)
                                .foregroundStyle(qTextSecondary)
                                .lineSpacing(4)
                        }
                        .padding(14)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .background(Color.white, in: RoundedRectangle(cornerRadius: 16, style: .continuous))
                    }
                }
                .padding(16)
            }
            .background(qBgCanvas.ignoresSafeArea())
            .navigationTitle(current == .terms ? "轻连 Qlink 软件许可及服务协议" : "轻连 Qlink 隐私保护指引")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .topBarLeading) {
                    Button(current == .terms ? "查看隐私指引" : "查看用户协议") {
                        current = current == .terms ? .privacy : .terms
                    }
                    .font(.footnote)
                }
                ToolbarItem(placement: .topBarTrailing) {
                    Button("完成", action: onClose)
                        .font(.footnote.weight(.semibold))
                }
            }
        }
    }
}
