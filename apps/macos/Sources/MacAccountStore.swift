#if os(macOS)
import AppKit
import CFNetwork
import Foundation

struct MacRecentConnection: Codable, Identifiable, Equatable {
    let deviceId: String
    var displayName: String
    var assistCode: String?
    var lastConnectedAt: Date
    var id: String { deviceId }
}

struct MacPartnerFavorite: Codable, Identifiable, Equatable {
    let deviceId: String
    var alias: String
    var note: String
    var id: String { deviceId }
}

struct MacQuickLaunchItem: Codable, Identifiable, Equatable {
    let id: String
    let kind: String // "app" | "desktop" | "privacy" | "view_only" | "gamepad" | "shell" | "files" | "forward"
    var name: String
    var param: String
    var icon: String? = nil
}

struct MacAppNotice: Identifiable, Equatable {
    let id = UUID()
    let title: String
    let detail: String
    let tone: String // "info" | "ok" | "warn"
    let time: String
}

struct MacQrCreateResponse: Decodable {
    let qr_id: String
    let poll_secret: String
    let qr_uri: String
    let expires_at_ms: Int64?
}

struct MacQrStatusResponse: Decodable {
    let status: String // "pending" | "scanned" | "confirmed" | "expired"
    let token: String?
    let user: AccountUser?
}

enum MacProxyMode: String, CaseIterable, Codable {
    case none
    case http
    case socks5

    var label: String {
        switch self {
        case .none: return "不使用代理"
        case .http: return "HTTP 代理"
        case .socks5: return "SOCKS5 代理"
        }
    }
}

struct MacProxyConfig: Codable, Equatable {
    var mode: MacProxyMode = .none
    var host: String = ""
    var port: String = ""
    var username: String = ""
    var password: String = ""

    var proxyUrl: String? {
        guard mode != .none else { return nil }
        let cleanHost = host.trimmingCharacters(in: .whitespacesAndNewlines)
        let cleanPort = port.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !cleanHost.isEmpty, let portNum = UInt16(cleanPort), portNum > 0 else { return nil }
        let scheme = mode == .http ? "http" : "socks5"
        let cleanUser = username.trimmingCharacters(in: .whitespacesAndNewlines)
        if !cleanUser.isEmpty {
            let encUser = cleanUser.addingPercentEncoding(withAllowedCharacters: .urlUserAllowed) ?? cleanUser
            let encPass = password.addingPercentEncoding(withAllowedCharacters: .urlPasswordAllowed) ?? password
            return "\(scheme)://\(encUser):\(encPass)@\(cleanHost):\(portNum)"
        }
        return "\(scheme)://\(cleanHost):\(portNum)"
    }
}

enum MacRoutingMode: String, CaseIterable, Codable {
    case directFirst = "direct_first"
    case relayAssist = "relay_assist"
    case forceRelay = "force_relay"

    var label: String {
        switch self {
        case .directFirst: return "直连优先"
        case .relayAssist: return "中继辅助"
        case .forceRelay: return "强制纯中转"
        }
    }
}

enum MacCloseAction: String, CaseIterable, Codable {
    case minimize
    case quit

    var label: String {
        switch self {
        case .minimize: return "最小化至菜单栏"
        case .quit: return "退出 Qlink"
        }
    }
}

enum MacModifierTarget: String, CaseIterable, Codable {
    case command
    case option
    case control

    var label: String {
        switch self {
        case .command: return "⌘ Command"
        case .option: return "⌥ Option"
        case .control: return "⌃ Control"
        }
    }
}

struct MacKeyMappingConfig: Codable, Equatable {
    var winKey: MacModifierTarget = .command
    var altKey: MacModifierTarget = .option
    var ctrlKey: MacModifierTarget = .control
}

struct MacTransferRecord: Identifiable, Equatable {
    let id: String
    let direction: String // "upload" | "download"
    let fileName: String
    let deviceName: String
    var status: String // "running" | "paused" | "done" | "error"
    var detail: String
    let time: String
    var doneBytes: UInt64 = 0
    var totalBytes: UInt64 = 0
    var speedBps: UInt64 = 0

    var fraction: Double {
        guard totalBytes > 0 else { return 0 }
        return min(1.0, max(0.0, Double(doneBytes) / Double(totalBytes)))
    }
}

struct MacBusyConflictInfo: Identifiable, Equatable {
    let targetDeviceId: String
    let targetDisplayName: String
    let controlledByName: String
    let viewOnly: Bool
    var id: String { targetDeviceId }
}

@MainActor
final class MacAccountStore: ObservableObject {
    @Published var hubHttp: String {
        didSet { UserDefaults.standard.set(hubHttp, forKey: "qlink.mac.hubHttp") }
    }
    @Published var token: String {
        didSet { UserDefaults.standard.set(token, forKey: "qlink.mac.token") }
    }
    @Published var themeMode: QThemeMode {
        didSet { UserDefaults.standard.set(themeMode.rawValue, forKey: "qlink.mac.themeMode") }
    }
    @Published var closeAction: MacCloseAction {
        didSet { UserDefaults.standard.set(closeAction.rawValue, forKey: "qlink.mac.closeAction") }
    }
    @Published var localDeviceName: String {
        didSet { UserDefaults.standard.set(localDeviceName, forKey: "qlink.mac.localDeviceName") }
    }
    @Published var assistAuthMode: String {
        didSet { UserDefaults.standard.set(assistAuthMode, forKey: "qlink.mac.assistAuthMode") }
    }
    @Published var customAssistCode: String {
        didSet { UserDefaults.standard.set(customAssistCode, forKey: "qlink.mac.customAssistCode") }
    }
    @Published var autoClipboardDetect: Bool {
        didSet { UserDefaults.standard.set(autoClipboardDetect, forKey: "qlink.mac.autoClipboardDetect") }
    }
    @Published var routingMode: MacRoutingMode {
        didSet {
            UserDefaults.standard.set(routingMode.rawValue, forKey: "qlink.mac.routingMode")
            let nextForce = (routingMode == .forceRelay)
            if forcePureRelay != nextForce {
                forcePureRelay = nextForce
            }
        }
    }
    @Published var forcePureRelay: Bool {
        didSet {
            UserDefaults.standard.set(forcePureRelay, forKey: "qlink.mac.forcePureRelay")
            if forcePureRelay && routingMode != .forceRelay {
                routingMode = .forceRelay
            } else if !forcePureRelay && routingMode == .forceRelay {
                routingMode = .directFirst
            }
        }
    }
    @Published var proxyConfig: MacProxyConfig {
        didSet {
            if let data = try? JSONEncoder().encode(proxyConfig) {
                UserDefaults.standard.set(data, forKey: "qlink.mac.proxyConfig")
            }
            applyProxyConfiguration()
        }
    }
    @Published var boundMacAddress: String {
        didSet { UserDefaults.standard.set(boundMacAddress, forKey: "qlink.mac.boundMac") }
    }
    @Published var wolEnabled: Bool {
        didSet { UserDefaults.standard.set(wolEnabled, forKey: "qlink.mac.wolEnabled") }
    }
    @Published var autoCheckUpdate: Bool {
        didSet { UserDefaults.standard.set(autoCheckUpdate, forKey: "qlink.mac.autoUpdate") }
    }
    @Published var preventSleepEnabled: Bool {
        didSet {
            UserDefaults.standard.set(preventSleepEnabled, forKey: "qlink.mac.preventSleep")
            if let hostManager = hostManagerRef, hostManager.preventSleepEnabled != preventSleepEnabled {
                hostManager.setPreventSleep(preventSleepEnabled)
            }
        }
    }
    @Published var defaultDownloadDir: String {
        didSet { UserDefaults.standard.set(defaultDownloadDir, forKey: "qlink.mac.downloadDir") }
    }
    @Published var clipboardDirection: String {
        didSet {
            UserDefaults.standard.set(clipboardDirection, forKey: "qlink.mac.clipboardDir")
            let bi = (clipboardDirection != "disabled")
            if bidirectionalClipboard != bi {
                bidirectionalClipboard = bi
            }
        }
    }
    @Published var bidirectionalClipboard: Bool {
        didSet {
            UserDefaults.standard.set(bidirectionalClipboard, forKey: "qlink.mac.bidirectionalClipboard")
        }
    }
    @Published var clipboardBlockSensitive: Bool {
        didSet { UserDefaults.standard.set(clipboardBlockSensitive, forKey: "qlink.mac.clipboardBlockSensitive") }
    }
    @Published var mapCommandToCtrlDefault: Bool {
        didSet { UserDefaults.standard.set(mapCommandToCtrlDefault, forKey: "qlink.mac.mapCmdToCtrl") }
    }
    @Published var macKeyMapping: MacKeyMappingConfig {
        didSet {
            if let data = try? JSONEncoder().encode(macKeyMapping) {
                UserDefaults.standard.set(data, forKey: "qlink.mac.macKeyMapping")
            }
        }
    }
    @Published var defaultQualityPreset: String {
        didSet { UserDefaults.standard.set(defaultQualityPreset, forKey: "qlink.mac.qualityPreset") }
    }
    @Published var softwareEncoder: Bool {
        didSet { UserDefaults.standard.set(softwareEncoder, forKey: "qlink.mac.softwareEncoder") }
    }
    @Published var remoteMicDefault: Bool {
        didSet { UserDefaults.standard.set(remoteMicDefault, forKey: "qlink.mac.remoteMicDefault") }
    }
    @Published var gamepadEnabled: Bool {
        didSet { UserDefaults.standard.set(gamepadEnabled, forKey: "qlink.mac.gamepadEnabled") }
    }
    @Published var muteHostOnControl: Bool {
        didSet { UserDefaults.standard.set(muteHostOnControl, forKey: "qlink.mac.muteHostOnControl") }
    }
    @Published var defaultPrivacyScreen: Bool {
        didSet { UserDefaults.standard.set(defaultPrivacyScreen, forKey: "qlink.mac.defaultPrivacyScreen") }
    }
    @Published var clientLockEnabled: Bool {
        didSet { UserDefaults.standard.set(clientLockEnabled, forKey: "qlink.mac.clientLockEnabled") }
    }
    @Published var clientLockPinHash: String {
        didSet { UserDefaults.standard.set(clientLockPinHash, forKey: "qlink.mac.clientLockPinHash") }
    }

    @Published var isClientLocked: Bool = false
    @Published var user: AccountUser? = nil {
        didSet {
            if let user, let data = try? JSONEncoder().encode(user) {
                UserDefaults.standard.set(data, forKey: "qlink.mac.user")
            } else if user == nil {
                UserDefaults.standard.removeObject(forKey: "qlink.mac.user")
            }
        }
    }
    @Published var devices: [AccountDevice] = []
    @Published var devicesLoaded: Bool = false
    @Published var devicesError: String? = nil
    @Published var recentConnections: [MacRecentConnection] = []
    @Published var partnerFavorites: [MacPartnerFavorite] = []
    @Published var quickLaunches: [String: [MacQuickLaunchItem]] = [:]
    @Published var portForwardSpecs: [String: [String]] = [:]
    @Published var notices: [MacAppNotice] = []
    @Published var unreadNotices: Int = 0
    @Published var isLoadingDevices: Bool = false
    @Published var hubHealth: HubHealth? = nil
    @Published var allowPureRelayFromHub: Bool = false
    @Published var allowCfRelayFromHub: Bool = false
    @Published var toastMessage: String? = nil

    // Control Session Lease & Nudge state
    @Published var activeControlTargetId: String? = nil
    @Published var activeNudges: [HubAccountClient.ControlNudgeItem] = []
    @Published var busyConflict: MacBusyConflictInfo? = nil

    // Configured proxy URLSession for macOS HTTP checks
    private(set) var configuredHttpSession: URLSession = URLSession.shared

    private var heartbeatTimer: Timer?
    private var devicePollTimer: Timer?
    private var controlHeartbeatTimer: Timer?
    private var foregroundObserver: NSObjectProtocol?
    private var isRefreshingDevices: Bool = false
    private var toastDismissTask: Task<Void, Never>?
    private weak var bridgeRef: QlinkBridge?
    private weak var hostManagerRef: MacHostManager?
    private var installedAppsCache: [InstalledDesktopApp] = []
    private var wallpaperB64Cache: String? = nil

    var isLoggedIn: Bool { !token.isEmpty && user != nil }
    var useRelayAssist: Bool { routingMode == .relayAssist }
    var effectiveForcePureRelay: Bool {
        (hubHealth?.allow_pure_relay ?? allowPureRelayFromHub) && forcePureRelay
    }

    init() {
        let ud = UserDefaults.standard
        self.hubHttp = ud.string(forKey: "qlink.mac.hubHttp") ?? HubAccountClient.defaultHubHttp
        let savedToken = ud.string(forKey: "qlink.mac.token") ?? ""
        self.token = savedToken
        if !savedToken.isEmpty {
            if let rawUser = ud.data(forKey: "qlink.mac.user"),
               let decodedUser = try? JSONDecoder().decode(AccountUser.self, from: rawUser) {
                self.user = decodedUser
            } else if let bootstrapUser = Self.bootstrapUser(fromToken: savedToken) {
                // Upgrade migration: hydrate immediate placeholder user from QLT1 token payload
                // so cold launch enters MainView instantaneously without flashing LoginView.
                self.user = bootstrapUser
                if let encoded = try? JSONEncoder().encode(bootstrapUser) {
                    ud.set(encoded, forKey: "qlink.mac.user")
                }
            }
            if let rawDevs = ud.data(forKey: "qlink.mac.cachedDevices"),
               let decodedDevs = try? JSONDecoder().decode([AccountDevice].self, from: rawDevs) {
                self.devices = decodedDevs
                self.devicesLoaded = !decodedDevs.isEmpty
            }
        }
        self.themeMode = QThemeMode(rawValue: ud.string(forKey: "qlink.mac.themeMode") ?? "light") ?? .light
        self.closeAction = MacCloseAction(rawValue: ud.string(forKey: "qlink.mac.closeAction") ?? "minimize") ?? .minimize
        self.localDeviceName = ud.string(forKey: "qlink.mac.localDeviceName") ?? (Host.current().localizedName ?? "Qlink Mac")
        self.assistAuthMode = ud.string(forKey: "qlink.mac.assistAuthMode") ?? "temp_only"
        self.customAssistCode = ud.string(forKey: "qlink.mac.customAssistCode") ?? ""
        self.autoClipboardDetect = ud.object(forKey: "qlink.mac.autoClipboardDetect") as? Bool ?? true

        let savedForceRelay = ud.bool(forKey: "qlink.mac.forcePureRelay")
        let savedRouting = MacRoutingMode(rawValue: ud.string(forKey: "qlink.mac.routingMode") ?? "")
        self.forcePureRelay = savedForceRelay
        self.routingMode = savedRouting ?? (savedForceRelay ? .forceRelay : .directFirst)

        if let rawProxy = ud.data(forKey: "qlink.mac.proxyConfig"),
           let decodedProxy = try? JSONDecoder().decode(MacProxyConfig.self, from: rawProxy) {
            self.proxyConfig = decodedProxy
        } else {
            self.proxyConfig = MacProxyConfig()
        }

        self.boundMacAddress = ud.string(forKey: "qlink.mac.boundMac") ?? ""
        self.wolEnabled = ud.bool(forKey: "qlink.mac.wolEnabled")
        self.autoCheckUpdate = ud.object(forKey: "qlink.mac.autoUpdate") as? Bool ?? true
        self.preventSleepEnabled = ud.object(forKey: "qlink.mac.preventSleep") as? Bool ?? true

        let defaultDl = FileManager.default.urls(for: .downloadsDirectory, in: .userDomainMask).first?
            .appendingPathComponent("Qlink", isDirectory: true).path
            ?? (NSHomeDirectory() as NSString).appendingPathComponent("Downloads/Qlink")
        self.defaultDownloadDir = ud.string(forKey: "qlink.mac.downloadDir") ?? defaultDl

        self.clipboardDirection = ud.string(forKey: "qlink.mac.clipboardDir") ?? "bidirectional"
        self.bidirectionalClipboard = ud.object(forKey: "qlink.mac.bidirectionalClipboard") as? Bool ?? true
        self.clipboardBlockSensitive = ud.object(forKey: "qlink.mac.clipboardBlockSensitive") as? Bool ?? true
        self.mapCommandToCtrlDefault = ud.object(forKey: "qlink.mac.mapCmdToCtrl") as? Bool ?? true

        if let rawMap = ud.data(forKey: "qlink.mac.macKeyMapping"),
           let decodedMap = try? JSONDecoder().decode(MacKeyMappingConfig.self, from: rawMap) {
            self.macKeyMapping = decodedMap
        } else {
            self.macKeyMapping = MacKeyMappingConfig()
        }

        self.defaultQualityPreset = ud.string(forKey: "qlink.mac.qualityPreset") ?? "自动"
        self.softwareEncoder = ud.bool(forKey: "qlink.mac.softwareEncoder")
        self.remoteMicDefault = ud.bool(forKey: "qlink.mac.remoteMicDefault")
        self.gamepadEnabled = ud.object(forKey: "qlink.mac.gamepadEnabled") as? Bool ?? true
        self.muteHostOnControl = ud.bool(forKey: "qlink.mac.muteHostOnControl")
        self.defaultPrivacyScreen = ud.bool(forKey: "qlink.mac.defaultPrivacyScreen")

        let lockEnabled = ud.bool(forKey: "qlink.mac.clientLockEnabled")
        let pinHash = ud.string(forKey: "qlink.mac.clientLockPinHash") ?? ""
        self.clientLockEnabled = lockEnabled && !pinHash.isEmpty
        self.clientLockPinHash = pinHash
        self.isClientLocked = lockEnabled && !pinHash.isEmpty

        if let raw = ud.data(forKey: "qlink.mac.recents"),
           let decoded = try? JSONDecoder().decode([MacRecentConnection].self, from: raw) {
            self.recentConnections = decoded
        }
        if let raw = ud.data(forKey: "qlink.mac.partnerFavs"),
           let decoded = try? JSONDecoder().decode([MacPartnerFavorite].self, from: raw) {
            self.partnerFavorites = decoded
        }
        if let raw = ud.data(forKey: "qlink.mac.quickLaunches"),
           let decoded = try? JSONDecoder().decode([String: [MacQuickLaunchItem]].self, from: raw) {
            self.quickLaunches = decoded
        }
        if let raw = ud.data(forKey: "qlink.mac.portForwards"),
           let decoded = try? JSONDecoder().decode([String: [String]].self, from: raw) {
            self.portForwardSpecs = decoded
        }

        applyProxyConfiguration()
    }

    func showToast(_ message: String) {
        toastMessage = message
        toastDismissTask?.cancel()
        toastDismissTask = Task {
            try? await Task.sleep(nanoseconds: 2_600_000_000)
            if !Task.isCancelled {
                toastMessage = nil
            }
        }
    }

    func pushNotice(title: String, detail: String, tone: String = "info") {
        let df = DateFormatter()
        df.dateFormat = "HH:mm"
        let item = MacAppNotice(title: title, detail: detail, tone: tone, time: df.string(from: Date()))
        notices.insert(item, at: 0)
        if notices.count > 30 {
            notices = Array(notices.prefix(30))
        }
        unreadNotices += 1
    }

    func bootstrap(bridge: QlinkBridge, hostManager: MacHostManager? = nil, skipNetwork: Bool = false) {
        self.bridgeRef = bridge
        self.hostManagerRef = hostManager
        applyProxyConfiguration()
        if let hostManager {
            syncHostPolicyFlags(to: hostManager)
            hostManager.setPreventSleep(preventSleepEnabled)
        }
        guard !skipNetwork else { return }
        // Start hosting/polling immediately when cached session is already valid at t=0.
        if isLoggedIn {
            startHostIfEligible()
            startDevicePolling()
            startHeartbeat()
        }
        Task {
            await self.checkHubHealth()
        }
        if !token.isEmpty {
            Task {
                await self.restoreSession(retryAttempt: 0)
            }
        }
    }

    func attachHostManager(_ hostManager: MacHostManager) {
        self.hostManagerRef = hostManager
        syncHostPolicyFlags(to: hostManager)
        hostManager.setPreventSleep(preventSleepEnabled)
    }

    func syncHostPolicyFlags(to hostManager: MacHostManager) {
        let mode: UInt32
        if !bidirectionalClipboard {
            mode = QlinkHostClipboardMode.disabled
        } else {
            switch clipboardDirection {
            case "send_only": mode = QlinkHostClipboardMode.sendOnly
            case "receive_only": mode = QlinkHostClipboardMode.receiveOnly
            case "disabled": mode = QlinkHostClipboardMode.disabled
            default: mode = QlinkHostClipboardMode.bidirectional
            }
        }
        hostManager.clipboardMode = mode
        hostManager.useSoftwareEncoder = softwareEncoder
        hostManager.blockSensitiveClipboard = clipboardBlockSensitive
        hostManager.applyPolicyFlags()
    }

    func applyProxyConfiguration() {
        let urlStr = proxyConfig.proxyUrl
        QlinkBridge.setProxyUrl(urlStr)

        let cfg = URLSessionConfiguration.default
        if proxyConfig.mode != .none,
           let host = proxyConfig.host.trimmingCharacters(in: .whitespacesAndNewlines) as String?,
           !host.isEmpty,
           let port = Int(proxyConfig.port.trimmingCharacters(in: .whitespacesAndNewlines)),
           port > 0 {
            var dict: [AnyHashable: Any] = [:]
            if proxyConfig.mode == .http {
                dict[kCFNetworkProxiesHTTPEnable as String] = true
                dict[kCFNetworkProxiesHTTPProxy as String] = host
                dict[kCFNetworkProxiesHTTPPort as String] = port
                dict["HTTPSEnable"] = true
                dict["HTTPSProxy"] = host
                dict["HTTPSPort"] = port
            } else if proxyConfig.mode == .socks5 {
                dict[kCFNetworkProxiesSOCKSEnable as String] = true
                dict[kCFNetworkProxiesSOCKSProxy as String] = host
                dict[kCFNetworkProxiesSOCKSPort as String] = port
            }
            cfg.connectionProxyDictionary = dict
        }
        configuredHttpSession = URLSession(configuration: cfg)
        HubAccountClient.httpSession = configuredHttpSession
    }

    func checkHubHealth() async {
        do {
            let h = try await HubAccountClient.health(hubHttp: hubHttp)
            hubHealth = h
            if let allow = h.allow_pure_relay {
                allowPureRelayFromHub = allow
                if !allow && forcePureRelay {
                    forcePureRelay = false
                }
            }
            if let allowCf = h.allow_cf_relay {
                allowCfRelayFromHub = allowCf
            }
        } catch {
            hubHealth = nil
        }
    }

    func updateHubRelayPolicyCache(allowPureRelay: Bool? = nil, allowCfRelay: Bool? = nil) {
        if let allowPureRelay {
            allowPureRelayFromHub = allowPureRelay
            if !allowPureRelay && forcePureRelay {
                forcePureRelay = false
            }
        }
        if let allowCfRelay {
            allowCfRelayFromHub = allowCfRelay
        }
        if let prev = hubHealth {
            hubHealth = HubHealth(
                status: prev.status,
                online_hosts: prev.online_hosts,
                sms_otp_enabled: prev.sms_otp_enabled,
                email_otp_enabled: prev.email_otp_enabled,
                wechat_enabled: prev.wechat_enabled,
                allow_pure_relay: allowPureRelay ?? prev.allow_pure_relay,
                allow_cf_relay: allowCfRelay ?? prev.allow_cf_relay,
                latencyMs: prev.latencyMs
            )
        }
    }

    private static func bootstrapUser(fromToken token: String) -> AccountUser? {
        let parts = token.split(separator: ".")
        guard parts.count >= 2, parts[0] == "QLT1" else { return nil }
        var b64 = String(parts[1])
            .replacingOccurrences(of: "-", with: "+")
            .replacingOccurrences(of: "_", with: "/")
        while b64.count % 4 != 0 { b64.append("=") }
        guard let data = Data(base64Encoded: b64),
              let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
              let uid = obj["uid"] as? String, !uid.isEmpty,
              let username = obj["u"] as? String, !username.isEmpty else {
            return nil
        }
        if let exp = obj["exp"] as? Double, exp > 0, Date().timeIntervalSince1970 >= exp {
            return nil
        }
        let email = username.contains("@") ? username : nil
        let disp = email?.components(separatedBy: "@").first ?? username
        return AccountUser(
            id: uid,
            username: username,
            display_name: disp,
            email: email,
            email_verified: nil,
            phone: nil,
            phone_verified: nil,
            is_admin: nil,
            bio: nil,
            avatar: nil,
            totp_enabled: nil,
            has_password: nil,
            recovery_codes_remaining: nil
        )
    }

    func restoreSession(retryAttempt: Int = 0) async {
        guard !token.isEmpty else { return }
        do {
            let me = try await HubAccountClient.me(hubHttp: hubHttp, token: token)
            self.user = me
            startHostIfEligible()
            startDevicePolling()
            startHeartbeat()
            await refreshDevices(silent: true, retryCount: 2)
            Task { @MainActor [weak self] in
                guard let self else { return }
                await self.bindCurrentMacIfReady()
                await self.refreshDevices(silent: true, retryCount: 1)
            }
        } catch let err as NSError {
            if err.code == 401 {
                self.logout()
            } else if retryAttempt < 3 {
                // Transient network/startup delay: preserve cached session & retry silently.
                let delayNs: UInt64 = retryAttempt == 0 ? 2_000_000_000 : 5_000_000_000
                try? await Task.sleep(nanoseconds: delayNs)
                if !self.token.isEmpty {
                    await self.restoreSession(retryAttempt: retryAttempt + 1)
                }
            }
        }
    }

    private func startHostIfEligible() {
        guard let host = hostManagerRef, host.allowRemoteAssist, !host.isHosting else { return }
        host.useSoftwareEncoder = softwareEncoder
        host.blockSensitiveClipboard = clipboardBlockSensitive
        host.startHosting(hubHttp: hubHttp, deviceName: localDeviceName)
    }

    // MARK: - Client Lock Screen (PIN)

    func setClientLockPin(currentPin: String, newPin: String, confirmPin: String) -> (ok: Bool, error: String?) {
        if !clientLockPinHash.isEmpty {
            guard qVerifyClientPin(currentPin.trimmingCharacters(in: .whitespacesAndNewlines), storedHash: clientLockPinHash) else {
                return (false, "当前锁屏密码错误")
            }
        }
        let check = qValidateClientPinFormat(newPin)
        guard check.ok else {
            return (false, check.error)
        }
        guard check.value == confirmPin.trimmingCharacters(in: .whitespacesAndNewlines) else {
            return (false, "两次输入的锁屏密码不一致")
        }
        clientLockPinHash = qHashClientPin(check.value)
        clientLockEnabled = true
        return (true, nil)
    }

    func disableClientLock(currentPin: String) -> (ok: Bool, error: String?) {
        if !clientLockPinHash.isEmpty {
            guard qVerifyClientPin(currentPin.trimmingCharacters(in: .whitespacesAndNewlines), storedHash: clientLockPinHash) else {
                return (false, "请输入正确的当前锁屏密码以关闭锁定")
            }
        }
        clientLockEnabled = false
        isClientLocked = false
        return (true, nil)
    }

    func verifyAndUnlockClient(pin: String) -> Bool {
        let clean = pin.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !clientLockPinHash.isEmpty, qVerifyClientPin(clean, storedHash: clientLockPinHash) else {
            return false
        }
        isClientLocked = false
        return true
    }

    func lockClientNow() {
        guard !clientLockPinHash.isEmpty else {
            showToast("请先在「账号与安全」中设置客户端锁屏 PIN")
            return
        }
        clientLockEnabled = true
        isClientLocked = true
    }

    // MARK: - Auth APIs (matching Windows LoginView)

    func sendEmailCode(email: String, purpose: String = "login") async throws -> SendCodeResult {
        try await HubAccountClient.sendCode(hubHttp: hubHttp, identifier: email, channel: "email", purpose: purpose)
    }

    func loginWithCode(email: String, code: String, totpCode: String? = nil) async throws {
        let (tok, u) = try await HubAccountClient.loginCode(
            hubHttp: hubHttp,
            identifier: email,
            code: code,
            channel: "email",
            totpCode: totpCode
        )
        await finishAuth(token: tok, user: u)
    }

    func loginWithPassword(username: String, password: String, totpCode: String? = nil) async throws {
        let (tok, u) = try await HubAccountClient.login(
            hubHttp: hubHttp,
            username: username,
            password: password,
            totpCode: totpCode
        )
        await finishAuth(token: tok, user: u)
    }

    func registerAccount(email: String, password: String, code: String) async throws {
        let (tok, u) = try await HubAccountClient.register(
            hubHttp: hubHttp,
            username: email,
            password: password,
            displayName: email.components(separatedBy: "@").first ?? email,
            code: code,
            channel: "email"
        )
        await finishAuth(token: tok, user: u)
    }

    func resetPassword(email: String, code: String, newPassword: String, totpCode: String? = nil) async throws {
        let (tok, u) = try await HubAccountClient.resetPassword(
            hubHttp: hubHttp,
            identifier: email,
            code: code,
            newPassword: newPassword,
            totpCode: totpCode
        )
        await finishAuth(token: tok, user: u)
    }

    func createQrSession() async throws -> MacQrCreateResponse {
        let base = HubAccountClient.normalizeHttp(hubHttp)
        guard let url = URL(string: "\(base)/api/auth/qr/create") else {
            throw NSError(domain: "QlinkQr", code: -1, userInfo: [NSLocalizedDescriptionKey: "无效的服务器地址"])
        }
        var req = URLRequest(url: url)
        req.httpMethod = "POST"
        req.timeoutInterval = 12
        req.setValue("application/json", forHTTPHeaderField: "Content-Type")
        let body: [String: Any] = [
            "device_name": localDeviceName.isEmpty ? (Host.current().localizedName ?? "Mac") : localDeviceName,
            "os_name": "macOS",
        ]
        req.httpBody = try JSONSerialization.data(withJSONObject: body)
        let (data, resp) = try await configuredHttpSession.data(for: req)
        guard let http = resp as? HTTPURLResponse, (200..<300).contains(http.statusCode) else {
            throw NSError(domain: "QlinkQr", code: -2, userInfo: [NSLocalizedDescriptionKey: "二维码服务暂不可用"])
        }
        return try JSONDecoder().decode(MacQrCreateResponse.self, from: data)
    }

    func pollQrStatus(qrId: String, pollSecret: String) async throws -> MacQrStatusResponse {
        let base = HubAccountClient.normalizeHttp(hubHttp)
        var comps = URLComponents(string: "\(base)/api/auth/qr/status")
        comps?.queryItems = [
            URLQueryItem(name: "qr_id", value: qrId),
            URLQueryItem(name: "poll_secret", value: pollSecret),
        ]
        guard let url = comps?.url else {
            throw NSError(domain: "QlinkQr", code: -1, userInfo: [NSLocalizedDescriptionKey: "无效请求"])
        }
        var req = URLRequest(url: url)
        req.httpMethod = "GET"
        req.timeoutInterval = 10
        let (data, _) = try await configuredHttpSession.data(for: req)
        return try JSONDecoder().decode(MacQrStatusResponse.self, from: data)
    }

    func finishAuth(token: String, user: AccountUser) async {
        self.token = token
        self.user = user
        startHostIfEligible()
        startDevicePolling()
        startHeartbeat()
        await refreshDevices(silent: true, retryCount: 2)
        Task { @MainActor [weak self] in
            guard let self else { return }
            await self.bindCurrentMacIfReady()
            await self.refreshDevices(silent: true, retryCount: 1)
        }
        pushNotice(title: "已登录账号", detail: user.display_name.isEmpty ? user.username : user.display_name, tone: "ok")
    }

    func updateProfile(displayName: String, bio: String, avatar: String) async throws {
        guard !token.isEmpty else { return }
        let updated = try await HubAccountClient.updateProfile(
            hubHttp: hubHttp,
            token: token,
            displayName: displayName,
            bio: bio,
            avatar: avatar
        )
        self.user = updated
        showToast("个人资料已更新")
    }

    func logout() {
        heartbeatTimer?.invalidate()
        heartbeatTimer = nil
        stopDevicePolling()
        stopControlHeartbeat()
        hostManagerRef?.stopHosting()
        bridgeRef?.disconnectAll()
        let prevTarget = activeControlTargetId
        let prevToken = token
        let prevHub = hubHttp
        let prevCtrlId = localControllerId
        let prevCtrlName = localControllerName
        activeControlTargetId = nil
        activeNudges.removeAll()
        token = ""
        user = nil
        devices = []
        devicesLoaded = false
        devicesError = nil
        isClientLocked = false
        UserDefaults.standard.removeObject(forKey: "qlink.mac.user")
        UserDefaults.standard.removeObject(forKey: "qlink.mac.cachedDevices")
        if let activeTarget = prevTarget, !prevToken.isEmpty, !prevCtrlId.isEmpty {
            Task.detached {
                _ = await HubAccountClient.controlSession(
                    hubHttp: prevHub,
                    token: prevToken,
                    targetDeviceId: activeTarget,
                    action: "release",
                    controllerDeviceId: prevCtrlId,
                    controllerName: prevCtrlName
                )
            }
        }
    }

    // MARK: - Control Session Lease & 15s Nudge Polling Loop

    private var localControllerId: String {
        hostManagerRef?.localDeviceId ?? bridgeRef?.localDeviceId ?? ""
    }

    private var localControllerName: String {
        let selfAlias = devices.first(where: { $0.device_id == localControllerId })?.displayLabel
        if let selfAlias, !selfAlias.isEmpty { return selfAlias }
        if !localDeviceName.isEmpty { return localDeviceName }
        return user?.display_name ?? "Mac"
    }

    func acquireControlSession(targetDeviceId: String, forceTakeover: Bool = false) async -> HubAccountClient.ControlSessionResult? {
        guard !token.isEmpty, !localControllerId.isEmpty else { return nil }
        if forceTakeover {
            _ = await HubAccountClient.controlSession(
                hubHttp: hubHttp,
                token: token,
                targetDeviceId: targetDeviceId,
                action: "force_disconnect",
                controllerDeviceId: localControllerId,
                controllerName: localControllerName
            )
        }
        let res = await HubAccountClient.controlSession(
            hubHttp: hubHttp,
            token: token,
            targetDeviceId: targetDeviceId,
            action: "acquire",
            controllerDeviceId: localControllerId,
            controllerName: localControllerName
        )
        if res?.ok == true {
            activeControlTargetId = targetDeviceId
            startControlHeartbeat(targetDeviceId: targetDeviceId)
        }
        return res
    }

    func startControlHeartbeat(targetDeviceId: String) {
        stopControlHeartbeat()
        activeControlTargetId = targetDeviceId
        controlHeartbeatTimer = Timer.scheduledTimer(withTimeInterval: 15.0, repeats: true) { [weak self] _ in
            Task { @MainActor [weak self] in
                guard let self, !self.token.isEmpty, !self.localControllerId.isEmpty else { return }
                let res = await HubAccountClient.controlSession(
                    hubHttp: self.hubHttp,
                    token: self.token,
                    targetDeviceId: targetDeviceId,
                    action: "heartbeat",
                    controllerDeviceId: self.localControllerId,
                    controllerName: self.localControllerName
                )
                if let incoming = res?.nudges, !incoming.isEmpty {
                    for item in incoming where !self.activeNudges.contains(where: { $0.id == item.id }) {
                        self.activeNudges.append(item)
                        self.pushNotice(
                            title: "收到远控让权提醒",
                            detail: "「\(item.from_name)」请求接管当前控制中的设备",
                            tone: "warn"
                        )
                    }
                }
            }
        }
    }

    func stopControlHeartbeat() {
        controlHeartbeatTimer?.invalidate()
        controlHeartbeatTimer = nil
    }

    func releaseControlSession(targetDeviceId: String) async {
        stopControlHeartbeat()
        if activeControlTargetId == targetDeviceId {
            activeControlTargetId = nil
        }
        activeNudges.removeAll()
        guard !token.isEmpty, !localControllerId.isEmpty else { return }
        _ = await HubAccountClient.controlSession(
            hubHttp: hubHttp,
            token: token,
            targetDeviceId: targetDeviceId,
            action: "release",
            controllerDeviceId: localControllerId,
            controllerName: localControllerName
        )
        await refreshDevices(silent: true)
    }

    func forceDisconnectControlSession(targetDeviceId: String) async {
        guard !token.isEmpty, !localControllerId.isEmpty else { return }
        _ = await HubAccountClient.controlSession(
            hubHttp: hubHttp,
            token: token,
            targetDeviceId: targetDeviceId,
            action: "force_disconnect",
            controllerDeviceId: localControllerId,
            controllerName: localControllerName
        )
        await refreshDevices(silent: true)
    }

    func nudgeDevice(targetDeviceId: String, controlledByName: String? = nil) async {
        guard !token.isEmpty, !localControllerId.isEmpty else {
            showToast("请先登录账号后再提醒对方")
            return
        }
        do {
            let res = try await HubAccountClient.nudgeDevice(
                hubHttp: hubHttp,
                token: token,
                targetDeviceId: targetDeviceId,
                fromDeviceId: localControllerId,
                fromName: localControllerName
            )
            if res.free == true {
                showToast(res.message ?? "设备当前空闲，可直接连接")
                await refreshDevices(silent: true)
            } else {
                showToast(res.message ?? "已提醒正在控制此设备的「\(controlledByName ?? "对方")」")
            }
        } catch {
            showToast(error.localizedDescription)
        }
    }

    func dismissNudge(id: String) {
        activeNudges.removeAll { $0.id == id }
    }

    // MARK: - Devices & Persistence

    func refreshDevices(silent: Bool = false, retryCount: Int = 1) async {
        guard !token.isEmpty else { return }
        if isRefreshingDevices && silent { return }
        isRefreshingDevices = true
        isLoadingDevices = true
        defer {
            isRefreshingDevices = false
            isLoadingDevices = false
        }
        let maxAttempts = max(1, retryCount)
        var lastErr: Error? = nil
        for attempt in 0..<maxAttempts {
            do {
                let list = try await HubAccountClient.listMyDevices(hubHttp: hubHttp, token: token)
                let sorted = list.sorted { a, b in
                    if a.online != b.online { return a.online && !b.online }
                    return a.displayLabel.localizedCaseInsensitiveCompare(b.displayLabel) == .orderedAscending
                }
                self.devices = sorted
                if let encoded = try? JSONEncoder().encode(sorted) {
                    UserDefaults.standard.set(encoded, forKey: "qlink.mac.cachedDevices")
                }
                self.devicesLoaded = true
                self.devicesError = nil
                if !silent {
                    showToast("已刷新设备状态")
                }
                return
            } catch {
                lastErr = error
                if attempt + 1 < maxAttempts {
                    try? await Task.sleep(nanoseconds: 800_000_000)
                }
            }
        }
        if let err = lastErr {
            self.devicesError = err.localizedDescription
            if !silent {
                showToast("刷新设备失败：\(err.localizedDescription)")
            }
        }
    }

    private func startDevicePolling() {
        stopDevicePolling()
        devicePollTimer = Timer.scheduledTimer(withTimeInterval: 10.0, repeats: true) { [weak self] _ in
            Task { @MainActor [weak self] in
                guard let self, !self.token.isEmpty, self.user != nil else { return }
                await self.refreshDevices(silent: true, retryCount: 1)
            }
        }
        foregroundObserver = NotificationCenter.default.addObserver(
            forName: NSApplication.didBecomeActiveNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            Task { @MainActor [weak self] in
                guard let self, !self.token.isEmpty, self.user != nil else { return }
                await self.refreshDevices(silent: true, retryCount: 1)
                await self.checkHubHealth()
            }
        }
    }

    private func stopDevicePolling() {
        devicePollTimer?.invalidate()
        devicePollTimer = nil
        if let obs = foregroundObserver {
            NotificationCenter.default.removeObserver(obs)
            foregroundObserver = nil
        }
    }

    func toggleFavorite(device: AccountDevice) async {
        guard !token.isEmpty else { return }
        let next = !(device.is_favorite ?? false)
        do {
            try await HubAccountClient.updateDevice(hubHttp: hubHttp, token: token, deviceId: device.device_id, isFavorite: next)
            await refreshDevices(silent: true)
            showToast(next ? "已加入收藏设备" : "已取消收藏")
        } catch {
            showToast(error.localizedDescription)
        }
    }

    func updateDeviceInfo(device: AccountDevice, alias: String, macAddress: String?) async {
        guard !token.isEmpty else { return }
        do {
            try await HubAccountClient.updateDevice(
                hubHttp: hubHttp,
                token: token,
                deviceId: device.device_id,
                alias: alias,
                macAddress: macAddress
            )
            if device.device_id == localControllerId, let macAddress {
                boundMacAddress = macAddress
            }
            await refreshDevices(silent: true)
            showToast("已更新设备信息")
        } catch {
            showToast(error.localizedDescription)
        }
    }

    func renameDevice(device: AccountDevice, alias: String) async {
        await updateDeviceInfo(device: device, alias: alias, macAddress: nil)
    }

    func unbindDevice(device: AccountDevice) async {
        guard !token.isEmpty else { return }
        do {
            try await HubAccountClient.unbindDevice(hubHttp: hubHttp, token: token, deviceId: device.device_id)
            await refreshDevices(silent: true)
            showToast("已移除设备")
        } catch {
            showToast(error.localizedDescription)
        }
    }

    func bindCurrentMacIfReady() async {
        guard !token.isEmpty, let u = user, let bridge = bridgeRef else { return }
        let devId = bridge.localDeviceId
        guard devId.hasPrefix("QL-") else { return }
        let pop = bridge.signBindPop(accountId: u.id)
        let hostName = localDeviceName.isEmpty ? (Host.current().localizedName ?? "Qlink Mac") : localDeviceName
        let needApps = installedAppsCache.isEmpty
        let needWallpaper = (wallpaperB64Cache == nil)
        let collected = await Task.detached(priority: .utility) { () -> (MacHardwareSnapshot, [InstalledDesktopApp]?, String?) in
            let snap = MacSystemServices.shared.collectHardwareSnapshot()
            let apps = needApps ? MacSystemServices.shared.scanInstalledApps(limit: 80) : nil
            let wall = needWallpaper ? MacSystemServices.shared.captureWallpaperBase64() : nil
            return (snap, apps, wall)
        }.value
        let snap = collected.0
        if let apps = collected.1 {
            installedAppsCache = apps
        }
        if let wall = collected.2 {
            wallpaperB64Cache = wall
        }
        let macToReport = boundMacAddress.isEmpty ? snap.primaryMac : boundMacAddress
        if boundMacAddress.isEmpty && !macToReport.isEmpty {
            boundMacAddress = macToReport
        }
        _ = await HubAccountClient.bindDevice(
            hubHttp: hubHttp,
            token: token,
            deviceId: devId,
            hostname: hostName,
            pop: pop,
            hardware: snap.toDictionary(),
            osName: "macos",
            allowControl: hostManagerRef?.allowRemoteAssist ?? true,
            macAddress: macToReport.isEmpty ? nil : macToReport,
            wallpaperB64: wallpaperB64Cache,
            installedApps: installedAppsCache.isEmpty ? nil : installedAppsCache
        )
    }

    func recordRecent(deviceId: String, displayName: String, assistCode: String? = nil) {
        let clean = deviceId.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !clean.isEmpty else { return }
        recentConnections.removeAll { $0.deviceId == clean }
        recentConnections.insert(
            MacRecentConnection(
                deviceId: clean,
                displayName: displayName.isEmpty ? clean : displayName,
                assistCode: assistCode,
                lastConnectedAt: Date()
            ),
            at: 0
        )
        if recentConnections.count > 12 {
            recentConnections = Array(recentConnections.prefix(12))
        }
        if let data = try? JSONEncoder().encode(recentConnections) {
            UserDefaults.standard.set(data, forKey: "qlink.mac.recents")
        }
    }

    func removeRecent(deviceId: String) {
        recentConnections.removeAll { $0.deviceId == deviceId }
        if let data = try? JSONEncoder().encode(recentConnections) {
            UserDefaults.standard.set(data, forKey: "qlink.mac.recents")
        }
    }

    func addPartnerFavorite(deviceId: String, alias: String, note: String) {
        let clean = deviceId.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !clean.isEmpty else { return }
        partnerFavorites.removeAll { $0.deviceId == clean }
        partnerFavorites.insert(
            MacPartnerFavorite(deviceId: clean, alias: alias.isEmpty ? clean : alias, note: note),
            at: 0
        )
        if let data = try? JSONEncoder().encode(partnerFavorites) {
            UserDefaults.standard.set(data, forKey: "qlink.mac.partnerFavs")
        }
    }

    func removePartnerFavorite(deviceId: String) {
        partnerFavorites.removeAll { $0.deviceId == deviceId }
        if let data = try? JSONEncoder().encode(partnerFavorites) {
            UserDefaults.standard.set(data, forKey: "qlink.mac.partnerFavs")
        }
    }

    func saveQuickLaunch(for deviceId: String, items: [MacQuickLaunchItem]) {
        quickLaunches[deviceId] = items
        if let data = try? JSONEncoder().encode(quickLaunches) {
            UserDefaults.standard.set(data, forKey: "qlink.mac.quickLaunches")
        }
    }

    func savePortForwardSpecs(for deviceId: String, specs: [String]) {
        portForwardSpecs[deviceId] = specs
        if let data = try? JSONEncoder().encode(portForwardSpecs) {
            UserDefaults.standard.set(data, forKey: "qlink.mac.portForwards")
        }
    }

    func resetAllPreferences(hostManager: MacHostManager) {
        themeMode = .light
        closeAction = .minimize
        autoClipboardDetect = true
        routingMode = .directFirst
        forcePureRelay = false
        proxyConfig = MacProxyConfig()
        clipboardDirection = "bidirectional"
        bidirectionalClipboard = true
        clipboardBlockSensitive = true
        mapCommandToCtrlDefault = true
        macKeyMapping = MacKeyMappingConfig()
        defaultQualityPreset = "自动"
        softwareEncoder = false
        remoteMicDefault = false
        gamepadEnabled = true
        muteHostOnControl = false
        defaultPrivacyScreen = false
        autoCheckUpdate = true

        hostManager.useHevcEncoder = false
        hostManager.captureSystemAudio = true
        hostManager.targetFps = 60
        hostManager.targetBitrateKbps = 8000
        hostManager.mapViewerCtrlToCommand = false
        hostManager.allowRemoteAssist = true
        hostManager.allowFileTransfer = true
        hostManager.clipboardMode = QlinkHostClipboardMode.bidirectional
        preventSleepEnabled = true
        hostManager.setPreventSleep(true)
        hostManager.applyPolicyFlags()
        showToast("已恢复所有默认设置")
    }

    private func startHeartbeat() {
        heartbeatTimer?.invalidate()
        heartbeatTimer = Timer.scheduledTimer(withTimeInterval: 40.0, repeats: true) { [weak self] _ in
            Task { @MainActor [weak self] in
                guard let self, !self.token.isEmpty, let bridge = self.bridgeRef else { return }
                let devId = bridge.localDeviceId
                guard devId.hasPrefix("QL-") else { return }
                let needApps = self.installedAppsCache.isEmpty
                let needWallpaper = (self.wallpaperB64Cache == nil)
                let collected = await Task.detached(priority: .utility) { () -> (MacHardwareSnapshot, [InstalledDesktopApp]?, String?) in
                    let snap = MacSystemServices.shared.collectHardwareSnapshot()
                    let apps = needApps ? MacSystemServices.shared.scanInstalledApps(limit: 80) : nil
                    let wall = needWallpaper ? MacSystemServices.shared.captureWallpaperBase64() : nil
                    return (snap, apps, wall)
                }.value
                let snap = collected.0
                if let apps = collected.1 {
                    self.installedAppsCache = apps
                }
                if let wall = collected.2 {
                    self.wallpaperB64Cache = wall
                }
                let macToReport = self.boundMacAddress.isEmpty ? snap.primaryMac : self.boundMacAddress
                let outcome = await HubAccountClient.heartbeatDevice(
                    hubHttp: self.hubHttp,
                    token: self.token,
                    deviceId: devId,
                    online: true,
                    hardware: snap.toDictionary(),
                    macAddress: macToReport.isEmpty ? nil : macToReport,
                    wallpaperB64: self.wallpaperB64Cache,
                    installedApps: self.installedAppsCache.isEmpty ? nil : self.installedAppsCache
                )
                if outcome == .deviceMissing {
                    await self.bindCurrentMacIfReady()
                }
            }
        }
    }

    func currentMacHardwareInfo() -> [String: Any] {
        MacSystemServices.shared.collectHardwareInfo()
    }

    // MARK: - Debug UI Audit Fixture Support

    #if DEBUG
    func configureForUiAudit(localDeviceId: String) {
        self.token = "ui-audit-token"
        self.isClientLocked = false
        self.user = AccountUser(
            id: "audit-user-01",
            username: "designer@qlinkapp.top",
            display_name: "轻连体验官",
            email: "designer@qlinkapp.top",
            email_verified: true,
            phone: nil,
            phone_verified: false,
            is_admin: true,
            bio: "macOS 原生桌面体验审核",
            avatar: "🚀",
            totp_enabled: true,
            has_password: true,
            recovery_codes_remaining: 6
        )

        let winDev = AccountDevice(
            device_id: "QL-8842-1094-7731-402A",
            short_id: "884210947",
            hostname: "STUDIO-WORKSTATION",
            os_name: "Windows 11 Pro",
            alias: "工作室主力 Win PC",
            allow_control: true,
            is_favorite: true,
            online: true,
            host_online: true,
            in_control: false,
            controlled_by_id: nil,
            controlled_by_name: nil,
            control_since_ms: nil,
            wallpaper_b64: nil,
            hardware: DeviceHardware(
                cpu: "AMD Ryzen 9 7950X 16-Core",
                gpu: "NVIDIA GeForce RTX 4090",
                ram_gb: 64,
                os_version: "Windows 11 24H2",
                screen: "3840×2160",
                lan_ip: "192.168.10.24"
            ),
            installed_apps: [
                InstalledDesktopApp(name: "Visual Studio Code", target: "Code.exe", icon: nil),
                InstalledDesktopApp(name: "Google Chrome", target: "chrome.exe", icon: nil),
                InstalledDesktopApp(name: "Blender 4.2", target: "blender.exe", icon: nil),
                InstalledDesktopApp(name: "终端 Terminal", target: "wt.exe", icon: nil),
            ],
            mac_address: "AA:BB:CC:11:22:33"
        )

        let offlineDev = AccountDevice(
            device_id: "QL-3109-4482-9910-81BC",
            short_id: "310944829",
            hostname: "HOME-NAS-SERVER",
            os_name: "Windows 11",
            alias: "家庭媒体服务器（离线）",
            allow_control: true,
            is_favorite: false,
            online: false,
            host_online: false,
            in_control: false,
            controlled_by_id: nil,
            controlled_by_name: nil,
            control_since_ms: nil,
            wallpaper_b64: nil,
            hardware: DeviceHardware(
                cpu: "Intel Core i5-13600K",
                gpu: "Intel UHD 770",
                ram_gb: 32,
                os_version: "Windows 11 23H2",
                screen: "2560×1440",
                lan_ip: "192.168.10.88"
            ),
            installed_apps: nil,
            mac_address: "00:1B:44:11:3A:B7"
        )

        let selfDev = AccountDevice(
            device_id: localDeviceId.isEmpty ? "QL-MAC0-0000-0000-0001" : localDeviceId,
            short_id: "662019384",
            hostname: Host.current().localizedName ?? "MacBook Pro",
            os_name: "macOS",
            alias: "本机 MacBook",
            allow_control: true,
            is_favorite: false,
            online: true,
            host_online: true,
            in_control: false,
            controlled_by_id: nil,
            controlled_by_name: nil,
            control_since_ms: nil,
            wallpaper_b64: nil,
            hardware: DeviceHardware(
                cpu: "Apple Silicon / Intel Mac",
                gpu: "macOS Metal GPU",
                ram_gb: 32,
                os_version: "macOS Sequoia",
                screen: "3456×2234",
                lan_ip: "192.168.10.12"
            ),
            installed_apps: nil,
            mac_address: "F0:18:98:11:22:33"
        )

        let iphoneDev = AccountDevice(
            device_id: "QL-IOS1-2026-8899-001F",
            short_id: "558291034",
            hostname: "iPhone 16 Pro",
            os_name: "iOS 18.3",
            alias: "随身 iPhone",
            allow_control: false,
            is_favorite: false,
            online: true,
            host_online: true,
            in_control: false,
            controlled_by_id: nil,
            controlled_by_name: nil,
            control_since_ms: nil,
            wallpaper_b64: nil,
            hardware: DeviceHardware(
                cpu: "Apple A18 Pro",
                gpu: "Apple GPU",
                ram_gb: 8,
                os_version: "iOS 18.3",
                screen: "2622×1206",
                lan_ip: "192.168.10.56"
            ),
            installed_apps: nil,
            mac_address: nil
        )

        self.devices = [winDev, selfDev, iphoneDev, offlineDev]
        self.devicesLoaded = true
        self.quickLaunches[winDev.device_id] = [
            MacQuickLaunchItem(id: "audit-ql-1", kind: "privacy", name: "隐私黑屏", param: ""),
            MacQuickLaunchItem(id: "audit-ql-2", kind: "shell", name: "远程终端", param: "main"),
            MacQuickLaunchItem(id: "audit-ql-3", kind: "app", name: "VS Code", param: "Code.exe"),
        ]
        self.portForwardSpecs[winDev.device_id] = ["18080:127.0.0.1:8080"]
        self.hubHealth = HubHealth(
            status: "ok",
            online_hosts: 18,
            sms_otp_enabled: false,
            email_otp_enabled: true,
            wechat_enabled: false,
            allow_pure_relay: false,
            allow_cf_relay: false,
            latencyMs: 24
        )
    }
    #endif
}
#endif
