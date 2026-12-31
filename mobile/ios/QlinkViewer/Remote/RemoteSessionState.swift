import Foundation
import LocalAuthentication
import QlinkCore
import Security
import SwiftUI
import UIKit

/// Minimal iOS Keychain wrapper (`kSecAttrAccessibleWhenUnlockedThisDeviceOnly`) for local
/// host auto-unlock credentials. Replaces plaintext `UserDefaults` storage.
enum QlinkKeychainStore {
    private static var service: String {
        "\(Bundle.main.bundleIdentifier ?? "io.qlink.ios").autounlock"
    }

    static func readString(account: String) -> String? {
        let query: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: account,
            kSecReturnData as String: true,
            kSecMatchLimit as String: kSecMatchLimitOne,
        ]
        var result: CFTypeRef?
        let status = SecItemCopyMatching(query as CFDictionary, &result)
        guard status == errSecSuccess, let data = result as? Data else { return nil }
        return String(data: data, encoding: .utf8)
    }

    @discardableResult
    static func saveString(_ value: String, account: String) -> Bool {
        if value.isEmpty {
            delete(account: account)
            return true
        }
        guard let data = value.data(using: .utf8) else { return false }
        let baseQuery: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: account,
        ]
        let attrs: [String: Any] = [
            kSecValueData as String: data,
            kSecAttrAccessible as String: kSecAttrAccessibleWhenUnlockedThisDeviceOnly,
        ]
        let updateStatus = SecItemUpdate(baseQuery as CFDictionary, attrs as CFDictionary)
        if updateStatus == errSecSuccess {
            return true
        }
        // An uncertain update result does not mean the existing credential is absent.
        guard updateStatus == errSecItemNotFound else { return false }
        var addQuery = baseQuery
        addQuery[kSecValueData as String] = data
        addQuery[kSecAttrAccessible as String] = kSecAttrAccessibleWhenUnlockedThisDeviceOnly
        return SecItemAdd(addQuery as CFDictionary, nil) == errSecSuccess
    }

    static func delete(account: String) {
        let query: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: account,
        ]
        SecItemDelete(query as CFDictionary)
    }
}

/// Authenticates the device owner via Face ID / Touch ID with automatic system passcode fallback.
/// Allows graceful completion when the device has no passcode set so dev devices are never deadlocked.
@MainActor
func authenticateWithDeviceOwner(reason: String, completion: @escaping (Bool, String?) -> Void) {
    let context = LAContext()
    context.interactionNotAllowed = false
    context.localizedFallbackTitle = "使用设备密码"
    var authError: NSError?
    if !context.canEvaluatePolicy(.deviceOwnerAuthentication, error: &authError) {
        if let err = authError, err.domain == LAError.errorDomain, err.code == LAError.passcodeNotSet.rawValue {
            completion(true, nil)
            return
        }
        completion(false, authError?.localizedDescription ?? "身份验证不可用")
        return
    }
    // Defer one runloop turn on MainActor so any active window rotation or sheet transition settles
    // before UIKit presents the system Face ID / Passcode dialog.
    DispatchQueue.main.async {
        context.evaluatePolicy(.deviceOwnerAuthentication, localizedReason: reason) { success, error in
            let isNoPasscode = (error as? LAError)?.code == .passcodeNotSet
            let errMessage = error?.localizedDescription
            Task { @MainActor in
                if success || isNoPasscode {
                    completion(true, nil)
                } else {
                    completion(false, errMessage)
                }
            }
        }
    }
}

enum IOSControlInputMode: String { case touch, mousePointer }

enum IOSExternalMouseMode: String, CaseIterable, Identifiable {
    case autoDesktopAbsolute = "desktop_abs"
    case gameRelativeLocked = "game_rel"
    case disabled = "disabled"

    var id: String { rawValue }

    var label: String {
        switch self {
        case .autoDesktopAbsolute: return "桌面绝对"
        case .gameRelativeLocked: return "游戏锁定"
        case .disabled: return "仅触控"
        }
    }

    var description: String {
        switch self {
        case .autoDesktopAbsolute:
            return "画布内隐藏系统圆点，零偏移绝对对齐，本地 120Hz 渲染虚拟光标（推荐办公）"
        case .gameRelativeLocked:
            return "启用系统指针锁定并直通原始相对位移，适合 FPS / 3D 视角游戏"
        case .disabled:
            return "停用外接鼠标直通，始终仅使用屏幕触控与虚拟光标"
        }
    }
}

enum IOSActivePointerSource: Equatable {
    case touchVirtual
    case indirectAbsolute
    case gcMouseVirtualAbsolute
    case hardwareRelativeLocked
}

enum IOSDirectTouchLongPressAction: String, CaseIterable {
    case leftDrag = "drag"
    case rightClick = "rightClick"

    var label: String {
        switch self {
        case .leftDrag: return "左键拖动"
        case .rightClick: return "右键菜单"
        }
    }
}

enum IOSMouseControlId: String, CaseIterable {
    case left, right, middle, scroll
}

enum IOSQualityPreset: Int, CaseIterable, Identifiable {
    case auto = 0
    case smooth = 1
    case hd = 2
    case uhd = 3
    case original = 4
    case ultra4k = 5

    var id: Int { rawValue }
    var label: String {
        switch self {
        case .auto: return "自动"
        case .smooth: return "流畅"
        case .hd: return "高清"
        case .uhd: return "超清"
        case .original: return "原画"
        case .ultra4k: return "极清"
        }
    }
    var subLabel: String {
        switch self {
        case .auto: return "智能"
        case .smooth: return "6M"
        case .hd: return "14M"
        case .uhd: return "24M"
        case .original: return "40M"
        case .ultra4k: return "60M"
        }
    }
    var bitrateKbps: Int {
        switch self {
        case .auto: return 14000
        case .smooth: return 6000
        case .hd: return 14000
        case .uhd: return 24000
        case .original: return 40000
        case .ultra4k: return 60000
        }
    }
    var isAuto: Bool { self == .auto }
}

enum IOSPrivacyMode: UInt32, CaseIterable, Identifiable {
    case off = 0
    case monitorOff = 1
    case privacyScreen = 2

    var id: UInt32 { rawValue }
    var label: String {
        switch self {
        case .off: return "不启用"
        case .monitorOff: return "关闭显示屏"
        case .privacyScreen: return "隐私屏保"
        }
    }
}

enum IOSPrivacyWallpaper: String, CaseIterable, Identifiable {
    case techGrid = "tech_grid"
    case pixelCity = "pixel_city"
    case oledBlack = "oled_black"
    case cyberRain = "cyber_rain"
    case crtGreen = "crt_green"
    case deepSpace = "deep_space"
    case rainyWindow = "rainy_window"
    case auroraForest = "aurora_forest"
    case retroHandheld = "retro_handheld"
    case synthwave = "synthwave"
    case inkZen = "ink_zen"
    case warmStudy = "warm_study"
    case ceramicDay = "ceramic_day"
    case solidBlack = "solid_black"

    var id: String { rawValue }
    var label: String {
        switch self {
        case .techGrid: return "科技网格"
        case .pixelCity: return "深夜像素"
        case .oledBlack: return "OLED极简"
        case .cyberRain: return "霓虹雨夜"
        case .crtGreen: return "CRT终端"
        case .deepSpace: return "深空星环"
        case .rainyWindow: return "雨夜窗景"
        case .auroraForest: return "极光雪林"
        case .retroHandheld: return "复古掌机"
        case .synthwave: return "蒸汽波网"
        case .inkZen: return "水墨禅意"
        case .warmStudy: return "暖光书房"
        case .ceramicDay: return "磨砂陶瓷"
        case .solidBlack: return "纯黑息屏"
        }
    }
    var swatchColor: Color {
        switch self {
        case .techGrid: return Color(red: 0.22, green: 0.70, blue: 1.0)
        case .pixelCity: return Color(red: 0.36, green: 0.54, blue: 0.90)
        case .oledBlack: return Color(red: 0.25, green: 0.61, blue: 1.0)
        case .cyberRain: return Color(red: 0.16, green: 0.83, blue: 0.91)
        case .crtGreen: return Color(red: 0.18, green: 0.88, blue: 0.47)
        case .deepSpace: return Color(red: 0.52, green: 0.58, blue: 1.0)
        case .rainyWindow: return Color(red: 0.45, green: 0.66, blue: 0.84)
        case .auroraForest: return Color(red: 0.21, green: 0.85, blue: 0.70)
        case .retroHandheld: return Color(red: 0.64, green: 0.74, blue: 0.45)
        case .synthwave: return Color(red: 0.84, green: 0.42, blue: 0.94)
        case .inkZen: return Color(red: 0.57, green: 0.64, blue: 0.70)
        case .warmStudy: return Color(red: 0.93, green: 0.66, blue: 0.32)
        case .ceramicDay: return Color(red: 0.82, green: 0.85, blue: 0.89)
        case .solidBlack: return Color(red: 0.11, green: 0.12, blue: 0.14)
        }
    }
}

enum IOSAutoHideToolbarMode: Int, CaseIterable {
    case never = 0
    case fullscreen = 1
    case always = 2

    var label: String {
        switch self {
        case .never: return "不隐藏"
        case .fullscreen: return "全屏隐藏"
        case .always: return "始终隐藏"
        }
    }
}

/// Three-stage balanced iOS background lifecycle state:
/// active -> warmKeepAlive (bounded grace countdown, 0 video) -> zeroPowerSuspended (0 battery) -> autoResuming.
enum IOSBackgroundSuspendState: Equatable {
    case active
    case warmKeepAlive(remainingSec: Int)
    case zeroPowerSuspended
    case autoResuming
}

/// Persisted snapshot of the last active remote session (used by Home cold-launch resume capsule within 15 min).
struct IOSLastActiveSession: Equatable {
    let deviceId: String
    let deviceName: String
    let timestamp: Double
}

/// Ephemeral in-container session snapshot restored upon seamless foreground auto-resume.
struct IOSSessionResumeSnapshot: Equatable {
    let deviceId: String
    let deviceName: String
    let isLandscape: Bool
    let zoomScale: CGFloat
    let inputMode: IOSControlInputMode
}

/// Single-flight finite state machine for UU-style frosted liquid glass Face ID / Touch ID host unlock.
enum IOSFaceIdUnlockPhase: Equatable {
    case hidden
    case ready
    case serviceGuide
    case savePassword
    case authenticating
    case unlocking
}

struct IOSQuickLaunchApp: Codable, Identifiable, Equatable {
    let id: String
    var name: String
    var command: String
}

struct IOSClipboardHistoryItem: Codable, Identifiable, Equatable {
    let id: String
    var text: String
    var updatedAt: TimeInterval
}

@MainActor
final class IOSClipboardHistoryStore: ObservableObject {
    static let shared = IOSClipboardHistoryStore()
    @Published private(set) var items: [IOSClipboardHistoryItem] = []

    private let defaults = UserDefaults.standard
    private let storageKey = "qlink.clipboard.history.v1"
    private let maxItems = 10
    private var lastCommittedPasteText: String = ""
    private var lastCommittedPasteAt: CFAbsoluteTime = 0

    init() {
        load()
    }

    nonisolated static func normalize(_ raw: String) -> String {
        raw.replacingOccurrences(of: "\r\n", with: "\n")
           .replacingOccurrences(of: "\r", with: "\n")
    }

    private func load() {
        guard let data = defaults.data(forKey: storageKey),
              let decoded = try? JSONDecoder().decode([IOSClipboardHistoryItem].self, from: data) else {
            items = []
            return
        }
        items = Array(decoded.prefix(maxItems))
    }

    private func save() {
        if let data = try? JSONEncoder().encode(items) {
            defaults.set(data, forKey: storageKey)
        }
    }

    func record(_ raw: String) {
        let normalized = Self.normalize(raw)
        guard !normalized.isEmpty else { return }
        let capped = normalized.count > 16_384 ? String(normalized.prefix(16_384)) : normalized
        items.removeAll { $0.text == capped }
        let entry = IOSClipboardHistoryItem(
            id: UUID().uuidString,
            text: capped,
            updatedAt: Date().timeIntervalSince1970
        )
        items.insert(entry, at: 0)
        if items.count > maxItems {
            items = Array(items.prefix(maxItems))
        }
        save()
    }

    /// 400ms duplicate-commit dedup lock protecting paste actions across IME & clipboard buttons.
    func canCommitPaste(_ raw: String) -> Bool {
        let normalized = Self.normalize(raw)
        guard !normalized.isEmpty else { return false }
        let now = CFAbsoluteTimeGetCurrent()
        if normalized == lastCommittedPasteText && (now - lastCommittedPasteAt) < 0.40 {
            return false
        }
        lastCommittedPasteText = normalized
        lastCommittedPasteAt = now
        return true
    }

    func remove(id: String) {
        items.removeAll { $0.id == id }
        save()
    }

    func clearAll() {
        items.removeAll()
        save()
    }
}

/// Single source of truth for iOS Remote Desktop session state, preferences, and Host dispatch.
@MainActor
final class RemoteSessionStore: ObservableObject {
    private let defaults = UserDefaults.standard

    // UI overlays & navigation
    @Published var showDrawer = false
    @Published var showKeyboard = false
    @Published var showFloatingHandwriting = false
    @Published var showKeymapEditor = false
    @Published var showFileTransferModal = false
    @Published var showTerminalModal = false
    @Published var showPortForwardModal = false
    @Published var showGuideOverlay = false
    @Published var guideStep = 0
    @Published var isPipMode = false
    @Published var isLandscape = false
    @Published var isExiting = false
    @Published var fullscreenWindowGuideActive = false
    @Published var toolbarCollapsed = false
    @Published var inlineToast: String? = nil
    @Published var controlNudgeBanner: String? = nil

    // Quick toggles
    @Published var soundEnabled = true
    @Published var viewOnly = false

    // Input & Keymap
    @Published var keymapEnabled: Bool
    @Published var inputMode: IOSControlInputMode
    @Published var showMouseButtons: Bool
    @Published var mouseButtonsOpacity: Double
    @Published var mouseControlPosVersion: Int = 0
    @Published var canvasExtraTouchActive: Bool = false
    @Published var tabletTouchMode: Bool
    @Published var virtualMouseInTouch: Bool
    @Published var precisionPointerMode: Bool = false
    @Published var directTouchLongPressAction: IOSDirectTouchLongPressAction

    let clipboardHistory = IOSClipboardHistoryStore.shared

    // Quality
    @Published var targetFps: Int
    /// Non-published timestamp of the latest user FPS or Super-Res transition; prevents the top-left
    /// HUD from flashing transient "稳帧" indicators while Host applies the newly requested FPS.
    var lastFpsSwitchAt: Date = .distantPast
    @Published var customBitrateMode: Bool
    @Published var qualityPreset: IOSQualityPreset
    @Published var customBitrateKbps: Double
    @Published var forceRelayBoost = false
    @Published var allowPureRelay = false
    @Published var allowCfRelay = false
    @Published var annotateMode = false
    @Published var isAssistSession = false
    private(set) var activeTargetDeviceId: String = ""

    private struct PerDeviceQualityMemory: Codable {
        let qualityPreset: Int
        let targetFps: Int
        let customBitrateMode: Bool
        let customBitrateKbps: Double
        let selectedScalePct: Int
    }

    // Screen
    @Published var selectedResolution = "FOLLOW_HOST"
    @Published var selectedScalePct = 100
    @Published var quickSwitchScreenInTopBar: Bool
    @Published var adaptiveNotchAvoidance: Bool
    @Published var preferredSessionLandscape: Bool
    @Published var superResLoadingLabel: String? = nil
    @Published var superResPendingAction: String? = nil
    private var superResTimeoutTask: Task<Void, Never>? = nil
    private var superResRequestedAt: Date? = nil
    private var manualResolutionTarget: (index: UInt32, width: UInt32, height: UInt32)? = nil
    private var pendingDisplayIndex: UInt32? = nil

    // Three-stage iOS Background Keep-Alive & Seamless Resume
    @Published var bgGraceDurationSec: Int
    @Published var bgAutoPipEnabled: Bool
    @Published var backgroundSuspendState: IOSBackgroundSuspendState = .active
    @Published var sessionSnapshot: IOSSessionResumeSnapshot? = nil
    @Published var activeFileTransferCount: Int = 0

    // UU-style Frosted Liquid Glass Face ID Unlock FSM
    @Published var faceIdUnlockPhase: IOSFaceIdUnlockPhase = .hidden
    @Published var faceIdUnlockErrorHint: String? = nil
    var lastConsumedUnlockFeedbackAt: Date = .distantPast

    /// Local first-frame stopwatch baseline so HUD / Network Status ticks from 00:00:00 immediately on first frame.
    var sessionFirstFrameAt: Date? = nil

    // One-click Remote Host Update state (pure-black progress overlay + auto-reconnect)
    @Published var hostUpdateActive: Bool = false
    @Published var hostUpdateStatusText: String = ""
    @Published var hostUpdateProgress: Double = 0.0
    @Published var hostUpdateStageIndex: Int = 0
    @Published var hostUpdateFailed: Bool = false
    @Published var hostUpdateAwaitingReconnect: Bool = false
    @Published var hostUpdateSawDisconnect: Bool = false
    @Published var hostUpdatePromptInfo: RemoteHostUpdateInfo? = nil
    @Published var hostUpdateExpectedVersion: String? = nil
    @Published var hostUpdateCheckDoneForSession: Bool = false
    var hostUpdatePreviousVersion: String = ""
    var hostUpdatePreviousResult: String = ""
    private var hostUpdateAckTask: Task<Void, Never>? = nil

    // Peripherals
    @Published var micQuickBarVisible: Bool
    @Published var micActive = false
    @Published var connectedGamepadCount = 0
    @Published var connectedKeyboardName = "无"
    @Published var connectedMouseName = "无"
    @Published var externalMouseMode: IOSExternalMouseMode
    @Published var externalKeyboardEnabled: Bool
    @Published var externalKeyboardIsCompositeMouse = false
    @Published var activePointerSource: IOSActivePointerSource = .touchVirtual
    @Published var externalMouseRuntimeDetail: String = ""

    // Security
    @Published var autoUnlockEnabled: Bool
    @Published var autoUnlockPassword: String
    @Published var lockOnDisconnect: Bool
    @Published var hostMuted: Bool
    @Published var restoreHostSoundOnExit: Bool
    @Published var privacyMode: IOSPrivacyMode
    @Published var privacyWallpaper: IOSPrivacyWallpaper
    @Published var clipboardSyncEnabled: Bool

    // More
    @Published var showDesktopNetworkHud: Bool
    @Published var autoHideToolbar: IOSAutoHideToolbarMode
    @Published var smartMouseEnabled: Bool
    @Published var pointerSpeed: Double

    // Keymap appearance & haptics
    @Published var keymapOpacity: Double
    @Published var keymapScale: Double
    @Published var cameraSensitivity: Double
    @Published var pinchZoomEnabled: Bool
    @Published var keyClickHaptic: Bool
    @Published var gamepadRumbleHaptic: Bool

    // Quick launch apps & tool order
    @Published var quickApps: [IOSQuickLaunchApp] = []
    @Published var toolOrder: [String] = ["files", "viewOnly", "terminal", "wol", "reboot", "shutdown"]

    init() {
        keymapEnabled = defaults.bool(forKey: "qlink.km.enabled")
        let savedInputMode: IOSControlInputMode =
            defaults.string(forKey: "qlink.input.mode") == "touch" ? .touch : .mousePointer
        inputMode = savedInputMode
        showMouseButtons = defaults.object(forKey: "qlink.mouse.btns") as? Bool ?? true
        let mop = defaults.object(forKey: "qlink.mouse.opacity") as? Double ?? 0.78
        mouseButtonsOpacity = min(1.0, max(0.15, mop))
        tabletTouchMode = (savedInputMode == .touch) && defaults.bool(forKey: "qlink.tablet.touch")
        virtualMouseInTouch = defaults.bool(forKey: "qlink.virtual.mouse")
        directTouchLongPressAction = IOSDirectTouchLongPressAction(rawValue: defaults.string(forKey: "qlink.touch.longpress") ?? "") ?? .leftDrag

        let savedFps = defaults.integer(forKey: "qlink.fps")
        targetFps = savedFps > 0 ? savedFps : 60
        customBitrateMode = defaults.bool(forKey: "qlink.custom.br.mode")
        qualityPreset = IOSQualityPreset(rawValue: defaults.integer(forKey: "qlink.quality.preset")) ?? .auto
        let savedBr = defaults.double(forKey: "qlink.custom.br.kbps")
        customBitrateKbps = savedBr >= 1000 ? savedBr : 8000
        defaults.removeObject(forKey: "qlink.quality.intent")
        quickSwitchScreenInTopBar = defaults.bool(forKey: "qlink.screen.quick")
        adaptiveNotchAvoidance = defaults.object(forKey: "qlink.screen.notch.v2") as? Bool ?? false
        preferredSessionLandscape = defaults.bool(forKey: "qlink.screen.preferredLandscape")
        let savedBgGrace = defaults.object(forKey: "qlink.bg.graceSec") as? Int ?? 180
        bgGraceDurationSec = Self.sanitizeBgGraceDuration(savedBgGrace)
        bgAutoPipEnabled = defaults.bool(forKey: "qlink.bg.autoPip")
        micQuickBarVisible = defaults.bool(forKey: "qlink.mic.bar")
        externalMouseMode = IOSExternalMouseMode(rawValue: defaults.string(forKey: "qlink.ext.mouse.mode") ?? "") ?? .autoDesktopAbsolute
        externalKeyboardEnabled = defaults.object(forKey: "qlink.ext.kb.enabled") as? Bool ?? true

        autoUnlockEnabled = defaults.bool(forKey: "qlink.sec.autounlock")
        autoUnlockPassword = ""
        lockOnDisconnect = defaults.bool(forKey: "qlink.sec.lockexit")
        hostMuted = defaults.bool(forKey: "qlink.sec.mutehost")
        restoreHostSoundOnExit = defaults.object(forKey: "qlink.sec.restoremute") as? Bool ?? true
        privacyMode = IOSPrivacyMode(rawValue: UInt32(defaults.integer(forKey: "qlink.sec.privacy"))) ?? .off
        privacyWallpaper = IOSPrivacyWallpaper(rawValue: defaults.string(forKey: "qlink.sec.privacy.wp") ?? "tech_grid") ?? .techGrid
        clipboardSyncEnabled = defaults.object(forKey: "qlink.sec.clip") as? Bool ?? false

        showDesktopNetworkHud = defaults.object(forKey: "qlink.hud.show") as? Bool ?? true
        autoHideToolbar = IOSAutoHideToolbarMode(rawValue: defaults.object(forKey: "qlink.toolbar.autohide") as? Int ?? 1) ?? .fullscreen
        smartMouseEnabled = defaults.object(forKey: "qlink.smartmouse") as? Bool ?? true
        let ps = defaults.double(forKey: "qlink.mouse.speed")
        pointerSpeed = ps >= 0.3 ? ps : 1.0
        let savedScale = defaults.integer(forKey: "qlink.screen.scale")
        selectedScalePct = savedScale > 0 ? savedScale : 100

        let op = defaults.object(forKey: "qlink.km.opacity") as? Double ?? 0.78
        keymapOpacity = op >= 0.15 ? min(1.0, op) : 0.78
        let sc = defaults.double(forKey: "qlink.km.scale")
        keymapScale = sc > 0.3 ? sc : 1.0
        let cs = defaults.double(forKey: "qlink.km.camsens")
        cameraSensitivity = cs > 0.1 ? cs : 1.0
        pinchZoomEnabled = defaults.object(forKey: "qlink.km.pinch") as? Bool ?? true
        keyClickHaptic = defaults.object(forKey: "qlink.km.haptic") as? Bool ?? true
        gamepadRumbleHaptic = defaults.object(forKey: "qlink.km.rumble") as? Bool ?? true

        if autoHideToolbar == .always {
            toolbarCollapsed = true
        }

        if let data = defaults.data(forKey: "qlink.quickapps"),
           let parsed = try? JSONDecoder().decode([IOSQuickLaunchApp].self, from: data) {
            quickApps = parsed
        }
        if let savedOrder = defaults.stringArray(forKey: "qlink.toolorder"), savedOrder.count >= 6 {
            toolOrder = savedOrder
        }
        migrateAllLegacyUnlockPasswordsFromUserDefaults()
        autoUnlockPassword = loadAndMigrateUnlockPassword(deviceId: nil) ?? ""
    }

    /// Re-reads user-configured defaults (e.g. modified in the "我的" tab before launching a session).
    func syncPrefsFromDefaults() {
        let savedFps = defaults.integer(forKey: "qlink.fps")
        targetFps = savedFps > 0 ? savedFps : 60
        customBitrateMode = defaults.bool(forKey: "qlink.custom.br.mode")
        qualityPreset = IOSQualityPreset(rawValue: defaults.integer(forKey: "qlink.quality.preset")) ?? .auto
        let savedBr = defaults.double(forKey: "qlink.custom.br.kbps")
        customBitrateKbps = savedBr >= 1000 ? savedBr : 8000
        let savedScale = defaults.integer(forKey: "qlink.screen.scale")
        selectedScalePct = savedScale > 0 ? savedScale : 100
        clipboardSyncEnabled = defaults.object(forKey: "qlink.sec.clip") as? Bool ?? false
        showDesktopNetworkHud = defaults.object(forKey: "qlink.hud.show") as? Bool ?? true
        showMouseButtons = defaults.object(forKey: "qlink.mouse.btns") as? Bool ?? true
        let mop = defaults.object(forKey: "qlink.mouse.opacity") as? Double ?? 0.78
        mouseButtonsOpacity = min(1.0, max(0.15, mop))
        if inputMode != .touch {
            tabletTouchMode = false
            precisionPointerMode = false
        }
        directTouchLongPressAction = IOSDirectTouchLongPressAction(rawValue: defaults.string(forKey: "qlink.touch.longpress") ?? "") ?? .leftDrag
        adaptiveNotchAvoidance = defaults.object(forKey: "qlink.screen.notch.v2") as? Bool ?? false
        preferredSessionLandscape = defaults.bool(forKey: "qlink.screen.preferredLandscape")
        let savedBgGrace = defaults.object(forKey: "qlink.bg.graceSec") as? Int ?? 180
        bgGraceDurationSec = Self.sanitizeBgGraceDuration(savedBgGrace)
        bgAutoPipEnabled = defaults.bool(forKey: "qlink.bg.autoPip")
    }

    // MARK: - Background Keep-Alive & Cold-Launch LastActiveSession Contract

    static let allowedBgGraceDurations: [Int] = [30, 60, 180, 300]

    static func sanitizeBgGraceDuration(_ raw: Int) -> Int {
        allowedBgGraceDurations.contains(raw) ? raw : 180
    }

    static func formatBgGraceDuration(_ sec: Int) -> String {
        switch sec {
        case 30: return "30秒"
        case 60: return "1分钟"
        case 180: return "3分钟(推荐)"
        case 300: return "5分钟"
        default: return "\(sec)秒"
        }
    }

    static func saveLastActiveSession(deviceId: String, name: String) {
        let cleanId = deviceId.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !cleanId.isEmpty else { return }
        let ud = UserDefaults.standard
        ud.set(cleanId, forKey: "qlink.lastActiveSession.deviceId")
        ud.set(name.trimmingCharacters(in: .whitespacesAndNewlines), forKey: "qlink.lastActiveSession.deviceName")
        ud.set(Date().timeIntervalSince1970, forKey: "qlink.lastActiveSession.timestamp")
    }

    static func loadLastActiveSession(maxAgeSec: TimeInterval = 15 * 60) -> IOSLastActiveSession? {
        let ud = UserDefaults.standard
        guard let id = ud.string(forKey: "qlink.lastActiveSession.deviceId"), !id.isEmpty else {
            return nil
        }
        let ts = ud.double(forKey: "qlink.lastActiveSession.timestamp")
        guard ts > 0, (Date().timeIntervalSince1970 - ts) <= maxAgeSec else {
            return nil
        }
        let name = ud.string(forKey: "qlink.lastActiveSession.deviceName") ?? id
        return IOSLastActiveSession(deviceId: id, deviceName: name, timestamp: ts)
    }

    static func clearLastActiveSession() {
        let ud = UserDefaults.standard
        ud.removeObject(forKey: "qlink.lastActiveSession.deviceId")
        ud.removeObject(forKey: "qlink.lastActiveSession.deviceName")
        ud.removeObject(forKey: "qlink.lastActiveSession.timestamp")
    }

    private static let legacyUnlockPwdPrefix = "qlink.sec.autounlock.pwd."
    private static let legacyUnlockPwdDefaultKey = "qlink.sec.autounlock.pwd"

    private static func keychainAccount(for deviceId: String?) -> String {
        if let deviceId, !deviceId.isEmpty {
            return "autounlock.pwd.\(deviceId)"
        }
        return "autounlock.pwd.default"
    }

    /// Sweeps any legacy plaintext auto-unlock passwords from `UserDefaults` into iOS Keychain
    /// and immediately removes the plaintext keys.
    private func migrateAllLegacyUnlockPasswordsFromUserDefaults() {
        let snapshot = defaults.dictionaryRepresentation()
        for key in snapshot.keys {
            if key == Self.legacyUnlockPwdDefaultKey {
                _ = loadAndMigrateUnlockPassword(deviceId: nil)
            } else if key.hasPrefix(Self.legacyUnlockPwdPrefix) {
                let devId = String(key.dropFirst(Self.legacyUnlockPwdPrefix.count))
                _ = loadAndMigrateUnlockPassword(deviceId: devId.isEmpty ? nil : devId)
            }
        }
    }

    private func loadAndMigrateUnlockPassword(deviceId: String?) -> String? {
        let account = Self.keychainAccount(for: deviceId)
        let legacyKey = (deviceId?.isEmpty == false)
            ? "\(Self.legacyUnlockPwdPrefix)\(deviceId!)"
            : Self.legacyUnlockPwdDefaultKey

        if let legacyPlaintext = defaults.string(forKey: legacyKey) {
            if !legacyPlaintext.isEmpty {
                let existing = QlinkKeychainStore.readString(account: account)
                if existing == nil || existing?.isEmpty == true {
                    if QlinkKeychainStore.saveString(legacyPlaintext, account: account) {
                        defaults.removeObject(forKey: legacyKey)
                    }
                } else {
                    defaults.removeObject(forKey: legacyKey)
                }
            } else {
                defaults.removeObject(forKey: legacyKey)
            }
        }
        return QlinkKeychainStore.readString(account: account)
    }

    private func saveUnlockPasswordToKeychain(_ password: String, deviceId: String?) {
        let account = Self.keychainAccount(for: deviceId)
        let legacyKey = (deviceId?.isEmpty == false)
            ? "\(Self.legacyUnlockPwdPrefix)\(deviceId!)"
            : Self.legacyUnlockPwdDefaultKey
        // Keep the legacy copy if the replacement could not be saved.
        if QlinkKeychainStore.saveString(password, account: account) {
            defaults.removeObject(forKey: legacyKey)
        }
    }

    private func loadAutoUnlockMemory(for cleanId: String) {
        if !cleanId.isEmpty {
            let enabledKey = "qlink.sec.autounlock.\(cleanId)"
            let perDevicePwd = loadAndMigrateUnlockPassword(deviceId: cleanId)
            if defaults.object(forKey: enabledKey) != nil || perDevicePwd != nil {
                autoUnlockEnabled = defaults.bool(forKey: enabledKey)
                autoUnlockPassword = perDevicePwd ?? ""
                return
            }
        }
        autoUnlockEnabled = defaults.bool(forKey: "qlink.sec.autounlock")
        autoUnlockPassword = loadAndMigrateUnlockPassword(deviceId: nil) ?? ""
    }

    /// Loads silently remembered quality & per-device auto-unlock settings for a specific target device.
    func loadQualityMemory(for deviceId: String) {
        let cleanId = deviceId.trimmingCharacters(in: .whitespacesAndNewlines)
        // A different device cannot satisfy the previous device's update verification.
        if activeTargetDeviceId != cleanId {
            if hostUpdateActive { dismissRemoteHostUpdate() }
            cancelSuperResConfirmation()
        }
        activeTargetDeviceId = cleanId
        hostUpdateCheckDoneForSession = false
        hostUpdatePromptInfo = nil
        if !hostUpdateActive {
            hostUpdateExpectedVersion = nil
            hostUpdatePreviousVersion = ""
            hostUpdatePreviousResult = ""
        }
        syncPrefsFromDefaults()
        loadAutoUnlockMemory(for: cleanId)
        guard !cleanId.isEmpty,
              let data = defaults.data(forKey: "qlink.devqual.\(cleanId)"),
              let mem = try? JSONDecoder().decode(PerDeviceQualityMemory.self, from: data) else {
            return
        }
        qualityPreset = IOSQualityPreset(rawValue: mem.qualityPreset) ?? .auto
        targetFps = mem.targetFps > 0 ? mem.targetFps : 60
        customBitrateMode = mem.customBitrateMode
        customBitrateKbps = mem.customBitrateKbps >= 1000 ? mem.customBitrateKbps : 8000
        selectedScalePct = min(100, max(50, mem.selectedScalePct))
    }

    func saveQualityMemoryForActiveDevice() {
        guard !activeTargetDeviceId.isEmpty else { return }
        let mem = PerDeviceQualityMemory(
            qualityPreset: qualityPreset.rawValue,
            targetFps: targetFps,
            customBitrateMode: customBitrateMode,
            customBitrateKbps: customBitrateKbps,
            selectedScalePct: selectedScalePct
        )
        if let data = try? JSONEncoder().encode(mem) {
            defaults.set(data, forKey: "qlink.devqual.\(activeTargetDeviceId)")
        }
    }

    var effectiveBitrateKbps: Int {
        customBitrateMode ? Int(customBitrateKbps) : qualityPreset.bitrateKbps
    }

    var estimatedMbPerMin: Int {
        max(8, Int((Double(effectiveBitrateKbps) * 60.0) / 8000.0 * 0.95))
    }

    var formattedEstimatedUsage: String {
        formattedEstimatedUsage(liveKbps: 0)
    }

    func formattedEstimatedUsage(liveKbps: Float) -> String {
        if !customBitrateMode && qualityPreset.isAuto {
            if liveKbps >= 200 {
                let liveMb = max(1, Int((Double(liveKbps) * 60.0) / 8000.0))
                return "动态智能调节（当前约 \(liveMb) MB/分钟）"
            }
            return "动态智能调节（按网络与画面实时自适应）"
        }
        let mbPerMin = Double(estimatedMbPerMin)
        let mbPerHour = mbPerMin * 60.0
        let hourText = mbPerHour >= 1024.0
            ? String(format: "%.2f GB/小时", mbPerHour / 1024.0)
            : String(format: "%.0f MB/小时", mbPerHour)
        let minText = mbPerMin >= 1024.0
            ? String(format: "%.2f GB/分钟", mbPerMin / 1024.0)
            : String(format: "%.0f MB/分钟", mbPerMin)
        return "\(minText)（约 \(hourText)）"
    }

    var privacyAttentionNeeded: Bool {
        privacyMode == .off && !lockOnDisconnect
    }

    func formattedSessionDataMb(_ bytes: UInt64) -> String {
        Self.formatTrafficBytes(bytes)
    }

    static func formatTrafficBytes(_ bytes: UInt64) -> String {
        let b = Double(bytes)
        let kb = 1024.0
        let mb = kb * 1024.0
        let gb = mb * 1024.0
        let tb = gb * 1024.0
        if b < kb {
            return "\(bytes) B"
        } else if b < mb {
            return String(format: "%.1f KB", b / kb)
        } else if b < gb {
            return String(format: "%.2f MB", b / mb)
        } else if b < tb {
            return String(format: "%.2f GB", b / gb)
        } else {
            return String(format: "%.2f TB", b / tb)
        }
    }

    func formattedDuration(_ secs: UInt64) -> String {
        let effectiveSecs: UInt64
        if secs > 0 {
            effectiveSecs = secs
        } else if let firstAt = sessionFirstFrameAt {
            effectiveSecs = UInt64(max(0, Int(Date().timeIntervalSince(firstAt))))
        } else {
            effectiveSecs = 0
        }
        return String(format: "%02d:%02d:%02d", effectiveSecs / 3600, (effectiveSecs % 3600) / 60, effectiveSecs % 60)
    }

    func persist() {
        defaults.set(keymapEnabled, forKey: "qlink.km.enabled")
        defaults.set(inputMode.rawValue, forKey: "qlink.input.mode")
        defaults.set(showMouseButtons, forKey: "qlink.mouse.btns")
        defaults.set(min(1.0, max(0.15, mouseButtonsOpacity)), forKey: "qlink.mouse.opacity")
        defaults.set(tabletTouchMode, forKey: "qlink.tablet.touch")
        defaults.set(virtualMouseInTouch, forKey: "qlink.virtual.mouse")
        defaults.set(directTouchLongPressAction.rawValue, forKey: "qlink.touch.longpress")
        defaults.set(targetFps, forKey: "qlink.fps")
        defaults.set(customBitrateMode, forKey: "qlink.custom.br.mode")
        defaults.set(qualityPreset.rawValue, forKey: "qlink.quality.preset")
        defaults.set(customBitrateKbps, forKey: "qlink.custom.br.kbps")
        defaults.set(quickSwitchScreenInTopBar, forKey: "qlink.screen.quick")
        defaults.set(adaptiveNotchAvoidance, forKey: "qlink.screen.notch.v2")
        defaults.set(preferredSessionLandscape, forKey: "qlink.screen.preferredLandscape")
        defaults.set(Self.sanitizeBgGraceDuration(bgGraceDurationSec), forKey: "qlink.bg.graceSec")
        defaults.set(bgAutoPipEnabled, forKey: "qlink.bg.autoPip")
        defaults.set(micQuickBarVisible, forKey: "qlink.mic.bar")
        defaults.set(externalMouseMode.rawValue, forKey: "qlink.ext.mouse.mode")
        defaults.set(externalKeyboardEnabled, forKey: "qlink.ext.kb.enabled")
        if !activeTargetDeviceId.isEmpty {
            defaults.set(autoUnlockEnabled, forKey: "qlink.sec.autounlock.\(activeTargetDeviceId)")
            saveUnlockPasswordToKeychain(autoUnlockPassword, deviceId: activeTargetDeviceId)
        } else {
            defaults.set(autoUnlockEnabled, forKey: "qlink.sec.autounlock")
            saveUnlockPasswordToKeychain(autoUnlockPassword, deviceId: nil)
        }
        defaults.set(lockOnDisconnect, forKey: "qlink.sec.lockexit")
        defaults.set(hostMuted, forKey: "qlink.sec.mutehost")
        defaults.set(restoreHostSoundOnExit, forKey: "qlink.sec.restoremute")
        defaults.set(Int(privacyMode.rawValue), forKey: "qlink.sec.privacy")
        defaults.set(privacyWallpaper.rawValue, forKey: "qlink.sec.privacy.wp")
        defaults.set(clipboardSyncEnabled, forKey: "qlink.sec.clip")
        defaults.set(showDesktopNetworkHud, forKey: "qlink.hud.show")
        defaults.set(autoHideToolbar.rawValue, forKey: "qlink.toolbar.autohide")
        defaults.set(smartMouseEnabled, forKey: "qlink.smartmouse")
        defaults.set(pointerSpeed, forKey: "qlink.mouse.speed")
        defaults.set(selectedScalePct, forKey: "qlink.screen.scale")
        defaults.set(min(1.0, max(0.15, keymapOpacity)), forKey: "qlink.km.opacity")
        defaults.set(keymapScale, forKey: "qlink.km.scale")
        defaults.set(cameraSensitivity, forKey: "qlink.km.camsens")
        defaults.set(pinchZoomEnabled, forKey: "qlink.km.pinch")
        defaults.set(keyClickHaptic, forKey: "qlink.km.haptic")
        defaults.set(gamepadRumbleHaptic, forKey: "qlink.km.rumble")
        if let data = try? JSONEncoder().encode(quickApps) {
            defaults.set(data, forKey: "qlink.quickapps")
        }
        defaults.set(toolOrder, forKey: "qlink.toolorder")
    }

    func pushQuality(to bridge: QlinkBridge) {
        lastFpsSwitchAt = Date()
        let isAuto = !customBitrateMode && qualityPreset.isAuto
        let br = max(2000, min(60_000, effectiveBitrateKbps))
        persist()
        saveQualityMemoryForActiveDevice()
        let clampedScale = min(100, max(50, selectedScalePct))
        let hostScale = (!customBitrateMode && qualityPreset == .smooth)
            ? min(clampedScale, 75)
            : clampedScale
        // iOS VideoToolbox HW decoder is 4:2:0 only; never advertise a misleading 4:4:4 request.
        let want444 = false
        // Immediately align iOS ProMotion display-link target tier with the newly chosen FPS.
        bridge.videoController.updateProMotionTier(preferredFps: Float(max(30, targetFps)))
        // Send ONLY ONE atomic `QualityIntent` message (mode=0 Auto; carries bitrate/FPS/scale cleanly).
        bridge.setQualityIntent(
            mode: 0,
            manualBitrateKbps: isAuto ? 0 : UInt32(br),
            maxFps: UInt32(max(15, targetFps)),
            manualScalePct: UInt32(hostScale),
            allow444: want444
        )
    }

    func applyPrivacy(_ mode: IOSPrivacyMode, bridge: QlinkBridge) {
        privacyMode = mode
        persist()
        switch mode {
        case .off:
            bridge.sendHostCommand(action: QLINK_HOST_ACTION_PRIVACY_SCREEN, enabled: false)
            bridge.sendHostCommand(action: QLINK_HOST_ACTION_TURN_OFF_MONITOR, enabled: false)
        case .monitorOff:
            bridge.sendHostCommand(action: QLINK_HOST_ACTION_TURN_OFF_MONITOR, enabled: true)
        case .privacyScreen:
            bridge.sendHostCommand(action: QLINK_HOST_ACTION_PRIVACY_SCREEN, enabled: true, arg: privacyWallpaper.rawValue)
        }
    }

    func applyPrivacyWallpaper(_ wp: IOSPrivacyWallpaper, bridge: QlinkBridge) {
        privacyWallpaper = wp
        privacyMode = .privacyScreen
        persist()
        bridge.sendHostCommand(action: QLINK_HOST_ACTION_PRIVACY_SCREEN, enabled: true, arg: wp.rawValue)
    }

    func applyHostMute(_ muted: Bool, bridge: QlinkBridge) {
        hostMuted = muted
        persist()
        bridge.sendHostCommand(action: QLINK_HOST_ACTION_MUTE_HOST, enabled: muted)
    }

    func applyRestoreMute(_ restore: Bool, bridge: QlinkBridge) {
        restoreHostSoundOnExit = restore
        persist()
        bridge.sendHostCommand(action: QLINK_HOST_ACTION_RESTORE_MUTE_EXIT, enabled: restore)
    }

    func applyLockOnDisconnect(_ lock: Bool, bridge: QlinkBridge) {
        lockOnDisconnect = lock
        persist()
        bridge.sendHostCommand(action: QLINK_HOST_ACTION_LOCK_ON_EXIT, enabled: lock)
    }

    func triggerAutoUnlockNow(using bridge: QlinkBridge) {
        guard bridge.isConnected, !viewOnly, !autoUnlockPassword.isEmpty else { return }
        bridge.sendHostCommand(
            action: QLINK_HOST_ACTION_UNLOCK_SESSION,
            enabled: true,
            arg: autoUnlockPassword
        )
    }

    func switchDisplay(_ idx: UInt32, bridge: QlinkBridge) {
        guard canStartResolutionRequest(bridge: bridge) else { return }
        guard let receipt = currentResolutionReceipt(bridge: bridge),
              receipt.host.displays.contains(where: { $0.index == idx }) else {
            showTransientToast("尚未取得显示器信息，请稍候")
            return
        }
        guard receipt.active.index != idx else { return }
        // Never optimistically move the active index; only the host may change it.
        beginResolutionRequest(mode: "display", command: "\(idx)", loadingText: "正在切换显示器...",
                               action: QLINK_HOST_ACTION_SWITCH_DISPLAY, displayTarget: idx, bridge: bridge)
    }

    private func hasGPUReceipt(_ encoder: String) -> Bool {
        let upper = encoder.uppercased()
        // Native host implementation advertises these actual converter labels. The generic
        // old "+SuperRes" request-derived marker is not proof of a GPU scaler.
        return upper.contains("NIS+RCAS") || upper.contains("FSR1 EASU+RCAS")
            || upper.contains("XESS-SPATIAL") || upper.contains("GPU SPATIAL SR")
    }

    private func hasUnverifiedLegacySRMarker(_ encoder: String) -> Bool {
        encoder.uppercased().contains("SUPERRES")
    }

    private func dimensionsMatch(_ width: UInt32, _ height: UInt32, _ targetWidth: UInt32, _ targetHeight: UInt32) -> Bool {
        guard width > 0, height > 0, targetWidth > 0, targetHeight > 0 else { return false }
        // Hardware codecs can align an odd dimension by one pixel.
        return abs(Int64(width) - Int64(targetWidth)) <= 2 && abs(Int64(height) - Int64(targetHeight)) <= 2
    }

    private func currentResolutionReceipt(bridge: QlinkBridge, after: Date? = nil) -> (host: HostResolutionReceipt, active: RemoteDisplayInfo)? {
        // These two receipts are from a fenced current desktop connection: complete raw
        // HostStatus and an actual submitted coded video frame, not SwiftUI layout or UI targets.
        guard bridge.isConnected, bridge.hasFirstVideoFrame, bridge.captureBlockedReason.isEmpty,
              bridge.lastTelemetryAt != .distantPast,
              Date().timeIntervalSince(bridge.lastTelemetryAt) < 2.5,
              let host = bridge.hostResolutionReceipt,
              let frame = bridge.submittedVideoReceipt,
              after.map({ host.observedAt > $0 && frame.submittedAt > $0 }) ?? true,
              host.width >= 320, host.height >= 240,
              dimensionsMatch(host.width, host.height, frame.width, frame.height),
              host.displayIndex == bridge.activeDisplayIndex,
              host.displays == bridge.displays,
              let active = host.displays.first(where: { $0.index == host.displayIndex }),
              active.width > 0, active.height > 0 else { return nil }
        return (host, active)
    }

    func confirmedResolutionDisplay(bridge: QlinkBridge) -> RemoteDisplayInfo? {
        currentResolutionReceipt(bridge: bridge)?.active
    }

    private func confirmedSuperResTier(bridge: QlinkBridge, after: Date? = nil) -> String? {
        guard let receipt = currentResolutionReceipt(bridge: bridge, after: after) else { return nil }
        let host = receipt.host
        let active = receipt.active
        let label: String
        if dimensionsMatch(host.width, host.height, 3840, 2160) { label = "4K" }
        else if dimensionsMatch(host.width, host.height, 2560, 1440) { label = "2K" }
        else { return nil }

        if active.is_virtual == true {
            // An enumerated virtual display is not enough: it must be the active one with matching mode.
            return dimensionsMatch(active.width, active.height, host.width, host.height) ? label : nil
        }
        // On the physical path a real GPU upscaler receipt AND actual enlarged stream are required.
        guard active.is_virtual == false, hasGPUReceipt(host.encoderName),
              host.width >= active.width, host.height >= active.height,
              (host.width > active.width || host.height > active.height) else { return nil }
        return label
    }

    func isNativeResolutionConfirmed(bridge: QlinkBridge, after: Date? = nil) -> Bool {
        guard let receipt = currentResolutionReceipt(bridge: bridge, after: after) else { return false }
        let host = receipt.host
        let active = receipt.active
        let physicalTopology = !host.displays.isEmpty && host.displays.allSatisfy { $0.is_virtual == false }
        guard physicalTopology, active.is_virtual == false,
              let nativeW = active.native_width, let nativeH = active.native_height,
              nativeW > 0, nativeH > 0, !host.encoderName.isEmpty,
              !hasGPUReceipt(host.encoderName), !hasUnverifiedLegacySRMarker(host.encoderName) else { return false }
        return dimensionsMatch(active.width, active.height, nativeW, nativeH)
            && dimensionsMatch(host.width, host.height, nativeW, nativeH)
    }

    func isSuperResConfirmedActive(bridge: QlinkBridge) -> Bool {
        confirmedSuperResTier(bridge: bridge) != nil
    }

    func activeSuperResTierLabel(bridge: QlinkBridge) -> String? {
        confirmedSuperResTier(bridge: bridge)
    }

    func cancelSuperResConfirmation() {
        superResTimeoutTask?.cancel()
        superResTimeoutTask = nil
        superResRequestedAt = nil
        manualResolutionTarget = nil
        pendingDisplayIndex = nil
        superResPendingAction = nil
        superResLoadingLabel = nil
    }

    private func canStartResolutionRequest(bridge: QlinkBridge) -> Bool {
        guard bridge.isConnected, bridge.hasFirstVideoFrame else {
            showTransientToast("画面未就绪，请稍候")
            return false
        }
        guard superResPendingAction == nil else {
            showTransientToast("分辨率切换中，请稍候")
            return false
        }
        return true
    }

    private func beginResolutionRequest(mode: String, command: String, loadingText: String,
                                        action: Int32 = QLINK_HOST_ACTION_SET_RESOLUTION,
                                        manualTarget: (index: UInt32, width: UInt32, height: UInt32)? = nil,
                                        displayTarget: UInt32? = nil,
                                        bridge: QlinkBridge) {
        cancelSuperResConfirmation()
        let requestedAt = Date()
        superResRequestedAt = requestedAt
        manualResolutionTarget = manualTarget
        pendingDisplayIndex = displayTarget
        superResPendingAction = mode
        superResLoadingLabel = loadingText
        lastFpsSwitchAt = Date()
        bridge.sendHostCommand(action: action, enabled: true, arg: command)
        superResTimeoutTask = Task { @MainActor [weak self] in
            try? await Task.sleep(nanoseconds: 15_000_000_000)
            guard let self, !Task.isCancelled, self.superResPendingAction == mode,
                  self.superResRequestedAt == requestedAt else { return }
            self.cancelSuperResConfirmation()
            let message: String
            switch mode {
            case "off": message = "原生分辨率还原尚未确认"
            case "manual": message = "分辨率切换尚未确认"
            case "display": message = "显示器切换尚未确认"
            default: message = "超分启动超时，尚未确认实际输出"
            }
            self.showTransientToast(message)
        }
    }

    func requestSuperRes(_ mode: String, bridge: QlinkBridge) {
        guard canStartResolutionRequest(bridge: bridge) else { return }
        if mode == "off", isNativeResolutionConfirmed(bridge: bridge) {
            showTransientToast("当前已为原生分辨率")
            return
        }
        if let tier = confirmedSuperResTier(bridge: bridge), tier.lowercased() == mode {
            showTransientToast("当前已开启 \(tier) 超分")
            return
        }
        switch mode {
        case "4k":
            selectedResolution = "3840x2160"
            beginResolutionRequest(mode: mode, command: "sr:4k", loadingText: "正在开启 4K 超分...", bridge: bridge)
        case "2k":
            selectedResolution = "2560x1440"
            beginResolutionRequest(mode: mode, command: "sr:2k", loadingText: "正在开启 2K 超分...", bridge: bridge)
        case "off":
            selectedResolution = "FOLLOW_HOST"
            beginResolutionRequest(mode: mode, command: "sr:off", loadingText: "正在还原原生分辨率...", bridge: bridge)
        default:
            return
        }
    }

    private static func dismissedHostUpdateKey(for deviceId: String) -> String {
        let cleanId = deviceId.trimmingCharacters(in: .whitespacesAndNewlines)
        return "qlink.hostUpdateDismissed.\(cleanId)"
    }

    func isHostUpdateDismissed(deviceId: String, version: String) -> Bool {
        let cleanId = deviceId.trimmingCharacters(in: .whitespacesAndNewlines)
        let normVer = AppUpdater.normalizedVersion(version)
        guard !cleanId.isEmpty, !normVer.isEmpty else { return false }
        let saved = defaults.stringArray(forKey: Self.dismissedHostUpdateKey(for: cleanId)) ?? []
        return saved.contains { AppUpdater.compareVersions($0, normVer) == .orderedSame }
    }

    func dismissHostUpdate(deviceId: String, version: String) {
        let cleanId = deviceId.trimmingCharacters(in: .whitespacesAndNewlines)
        let normVer = AppUpdater.normalizedVersion(version)
        guard !cleanId.isEmpty, !normVer.isEmpty else { return }
        let key = Self.dismissedHostUpdateKey(for: cleanId)
        var saved = defaults.stringArray(forKey: key) ?? []
        if !saved.contains(where: { AppUpdater.compareVersions($0, normVer) == .orderedSame }) {
            saved.append(normVer)
            if saved.count > 12 {
                saved = Array(saved.suffix(12))
            }
            defaults.set(saved, forKey: key)
        }
    }

    static func parseHostUpdateFailureReason(_ raw: String) -> String? {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return nil }
        if let data = trimmed.data(using: .utf8),
           let obj = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any] {
            if let ok = obj["ok"] as? Bool, ok { return nil }
            if let status = (obj["status"] as? String)?.trimmingCharacters(in: .whitespacesAndNewlines).lowercased(),
               status == "ok" || status == "success" || status == "succeeded" || status == "up_to_date" {
                return nil
            }
            for key in ["error", "reason", "message", "detail"] {
                if let val = obj[key] as? String {
                    let clean = val.trimmingCharacters(in: .whitespacesAndNewlines)
                    if !clean.isEmpty {
                        return String(clean.prefix(120))
                    }
                }
            }
            if let status = (obj["status"] as? String)?.trimmingCharacters(in: .whitespacesAndNewlines),
               !status.isEmpty {
                return String(status.prefix(120))
            }
            return nil
        }
        let lower = trimmed.lowercased()
        if lower == "ok" || lower == "success" || lower == "succeeded" || lower == "up_to_date" {
            return nil
        }
        return String(trimmed.prefix(120))
    }

    func startRemoteHostUpdate(bridge: QlinkBridge, expectedVersion: String? = nil) {
        // Ignore duplicated UI actions; a completed/failed presentation must be dismissed first.
        guard !hostUpdateActive, bridge.isConnected else { return }
        hostUpdateAckTask?.cancel()
        showDrawer = false
        hostUpdatePromptInfo = nil
        hostUpdatePreviousVersion = bridge.hostAppVersion.trimmingCharacters(in: .whitespacesAndNewlines)
        hostUpdatePreviousResult = bridge.lastUpdateResult
        hostUpdateExpectedVersion = nil
        if let expectedVersion {
            let norm = AppUpdater.normalizedVersion(expectedVersion)
            if !norm.isEmpty { hostUpdateExpectedVersion = norm }
        }
        // When the drawer requests an unspecified update, only the host's own download/install
        // status can establish the target. A later unrelated release fetch is not update evidence.
        hostUpdateActive = true
        hostUpdateFailed = false
        hostUpdateAwaitingReconnect = false
        hostUpdateSawDisconnect = false
        hostUpdateStageIndex = 0
        hostUpdateProgress = 0.04
        hostUpdateStatusText = "正在向被控端请求更新..."
        bridge.sendHostCommand(action: QLINK_HOST_ACTION_UPDATE_HOST, enabled: true, arg: "")
        hostUpdateAckTask = Task { @MainActor [weak self] in
            try? await Task.sleep(nanoseconds: 12_000_000_000)
            guard let self, !Task.isCancelled, self.hostUpdateActive, self.hostUpdateStageIndex == 0, !self.hostUpdateAwaitingReconnect, !self.hostUpdateFailed else { return }
            self.hostUpdateFailed = true
            self.hostUpdateStatusText = "被控端未响应更新指令（旧版被控端需先手动升级一次）"
        }
    }

    func dismissRemoteHostUpdate(clearExpectedVersion: Bool = true) {
        hostUpdateAckTask?.cancel()
        hostUpdateAckTask = nil
        hostUpdateActive = false
        hostUpdateFailed = false
        hostUpdateAwaitingReconnect = false
        hostUpdateSawDisconnect = false
        hostUpdateStatusText = ""
        hostUpdateProgress = 0
        hostUpdateStageIndex = 0
        if clearExpectedVersion {
            hostUpdateExpectedVersion = nil
            hostUpdatePreviousVersion = ""
            hostUpdatePreviousResult = ""
        }
    }

    func handleHostStatusMessage(_ msg: String, bridge: QlinkBridge) {
        // These HostStatus events describe an input-release fence, not execution or new control rights.
        // Never replay an old key/click: the user can explicitly perform a new action after release.
        switch msg {
        case "input_handoff_pending":
            showTransientToast("等待上一控制会话释放输入，请稍后重试")
            return
        case "input_release_pending":
            showTransientToast("正在安全释放按键，暂缓输入")
            return
        case "input_handoff_resolved":
            showTransientToast("上一会话输入释放完成")
            return
        default:
            break
        }
        if msg.hasPrefix("unlock_failed:") {
            // When the Face ID unlock FSM handled or is awaiting feedback, RemoteWorkspaceShell
            // renders `bridge.lastAutoUnlockFeedback` inline without emitting a duplicate error toast.
            if faceIdUnlockPhase == .unlocking
                || faceIdUnlockPhase == .serviceGuide
                || faceIdUnlockErrorHint != nil
                || Date().timeIntervalSince(lastConsumedUnlockFeedbackAt) < 0.8 {
                return
            }
            let detail = String(msg.dropFirst("unlock_failed:".count)).trimmingCharacters(in: .whitespacesAndNewlines)
            if detail.contains("SECURE_DESKTOP_PRIVILEGE_REQUIRED") {
                showTransientToast(
                    "自动解锁失败：被控端需开启「系统服务权限 (QlinkHostService)」才能操作 Windows 锁屏界面，请重新安装或开启服务模式",
                    duration: 5.5
                )
            } else if detail.contains("UNLOCK_STILL_LOCKED") {
                showTransientToast(
                    "自动解锁未通过：被控电脑仍处于锁屏状态，请核对已保存的 Windows 锁屏密码 / PIN 是否正确",
                    duration: 5.0
                )
            } else if detail.contains("UNLOCK_DESKTOP_ATTACH_FAILED") {
                showTransientToast(
                    "自动解锁失败：被控端无法接入 Windows 锁屏安全桌面，请确认系统服务运行正常或先手动解锁一次",
                    duration: 5.5
                )
            } else if detail.isEmpty {
                showTransientToast("自动解锁失败，请检查被控端锁屏密码或服务权限", duration: 4.0)
            } else {
                showTransientToast("自动解锁失败：\(detail)", duration: 4.5)
            }
            return
        }
        if msg.hasPrefix("sr_progress:") {
            let body = String(msg.dropFirst("sr_progress:".count))
            if body.hasPrefix("ready") {
                // Legacy hosts emit optimistic "ready"; only actual current telemetry and active display
                // may prove completion. Keep the existing pending indicator and 15s deadline.
                reconcileSuperResConfirmation(bridge: bridge)
                return
            }
            guard let pending = superResPendingAction else { return }
            let enablingSR = pending == "2k" || pending == "4k"
            if body.hasPrefix("creating"), enablingSR {
                superResLoadingLabel = "正在启动虚拟超级屏..."
            } else if body.hasPrefix("switching"), enablingSR {
                superResLoadingLabel = "正在切换超分分辨率..."
            } else if body.hasPrefix("restoring"), pending == "off" {
                superResLoadingLabel = "正在还原原生分辨率..."
            } else if body.hasPrefix("encoding") {
                superResLoadingLabel = "正在同步高清画面..."
            }
            return
        }
        if msg.hasPrefix("resolution_error:") {
            let reason = String(msg.dropFirst("resolution_error:".count)).trimmingCharacters(in: .whitespacesAndNewlines)
            cancelSuperResConfirmation()
            showTransientToast(reason.isEmpty ? "分辨率切换失败" : reason)
            return
        }
        if msg.hasPrefix("host_update:") {
            // Late or unsolicited status must not recreate a dismissed update overlay.
            guard hostUpdateActive, !hostUpdateFailed else { return }
            let parts = msg.split(separator: ":", maxSplits: 3, omittingEmptySubsequences: false).map(String.init)
            let phase = parts.count > 1 ? parts[1] : ""
            let phaseIndex: [String: Int] = ["checking": 0, "downloading": 1, "verifying": 2, "installing": 3, "restarting": 4]
            guard phase == "error" || phase == "up_to_date" || phaseIndex[phase] != nil else { return }
            if let nextStage = phaseIndex[phase], nextStage < hostUpdateStageIndex { return }
            if phase == "up_to_date" && hostUpdateAwaitingReconnect { return }
            hostUpdateAckTask?.cancel()
            hostUpdateAckTask = nil
            let rawPct = parts.count > 2 ? (Double(parts[2]) ?? 0) : 0
            let pct = rawPct.isFinite ? min(100, max(0, rawPct)) : 0
            let detail = parts.count > 3 ? parts[3] : ""
            switch phase {
            case "checking":
                hostUpdateActive = true
                hostUpdateFailed = false
                hostUpdateStageIndex = 0
                hostUpdateProgress = 0.08
                hostUpdateStatusText = "正在检查最新版本..."
            case "up_to_date":
                dismissRemoteHostUpdate()
                showTransientToast(detail.isEmpty ? "被控端已是最新版本" : "被控端已是最新版本 v\(detail)")
            case "downloading":
                hostUpdateActive = true
                hostUpdateFailed = false
                hostUpdateStageIndex = 1
                hostUpdateProgress = max(0.08, min(0.90, pct / 100.0))
                let normDetail = AppUpdater.normalizedVersion(detail)
                if hostUpdateExpectedVersion == nil,
                   normDetail.contains("."),
                   normDetail.first?.isNumber == true {
                    hostUpdateExpectedVersion = normDetail
                }
                let pctInt = Int(pct.rounded())
                hostUpdateStatusText = detail.isEmpty ? "正在下载更新包 (\(pctInt)%)" : "正在下载 v\(detail) (\(pctInt)%)"
            case "verifying":
                hostUpdateActive = true
                hostUpdateFailed = false
                hostUpdateStageIndex = 2
                hostUpdateProgress = 0.92
                hostUpdateStatusText = "正在校验安装包..."
            case "installing":
                hostUpdateActive = true
                hostUpdateFailed = false
                hostUpdateStageIndex = 3
                hostUpdateProgress = 0.95
                hostUpdateAwaitingReconnect = true
                let normDetail = AppUpdater.normalizedVersion(detail)
                if hostUpdateExpectedVersion == nil,
                   normDetail.contains("."),
                   normDetail.first?.isNumber == true {
                    hostUpdateExpectedVersion = normDetail
                }
                hostUpdateStatusText = detail.isEmpty ? "正在安装更新..." : "正在安装 v\(detail)..."
            case "restarting":
                hostUpdateActive = true
                hostUpdateFailed = false
                hostUpdateStageIndex = 4
                hostUpdateProgress = 0.98
                hostUpdateAwaitingReconnect = true
                hostUpdateStatusText = "被控端重启中，完成后自动恢复连接..."
            case "error":
                hostUpdateActive = true
                hostUpdateFailed = true
                hostUpdateAwaitingReconnect = false
                hostUpdateStatusText = detail.isEmpty ? "更新失败，请稍后重试" : "更新失败：\(detail)"
            default:
                break
            }
        }
    }

    func reconcileSuperResConfirmation(bridge: QlinkBridge) {
        guard let pending = superResPendingAction, let requestedAt = superResRequestedAt else { return }
        let matched: Bool
        switch pending {
        case "4k":
            matched = confirmedSuperResTier(bridge: bridge, after: requestedAt) == "4K"
        case "2k":
            matched = confirmedSuperResTier(bridge: bridge, after: requestedAt) == "2K"
        case "off":
            matched = isNativeResolutionConfirmed(bridge: bridge, after: requestedAt)
        case "manual":
            if let target = manualResolutionTarget,
               let receipt = currentResolutionReceipt(bridge: bridge, after: requestedAt) {
                matched = receipt.active.index == target.index
                    && dimensionsMatch(receipt.active.width, receipt.active.height, target.width, target.height)
            } else { matched = false }
        case "display":
            if let target = pendingDisplayIndex,
               let receipt = currentResolutionReceipt(bridge: bridge, after: requestedAt) {
                matched = receipt.active.index == target
            } else { matched = false }
        default:
            matched = false
        }
        guard matched else { return }
        let manual = manualResolutionTarget
        cancelSuperResConfirmation()
        // Existing resolution operations re-apply quality; changing monitor alone did not.
        if pending != "display" { pushQuality(to: bridge) }
        if pending == "display" {
            showTransientToast("已切换显示器")
        } else if pending == "4k" {
            showTransientToast("已开启 4K 超分")
        } else if pending == "2k" {
            showTransientToast("已开启 2K 超分")
        } else if let manual, pending == "manual" {
            showTransientToast("已切换分辨率至 \(manual.width)×\(manual.height)")
        } else {
            showTransientToast("已还原原生分辨率")
        }
    }

    func applyResolution(spec: String, width: Int, height: Int, bridge: QlinkBridge) {
        if spec == "FOLLOW_HOST" {
            requestSuperRes("off", bridge: bridge)
            return
        }
        guard canStartResolutionRequest(bridge: bridge) else { return }
        guard let w = UInt32(exactly: width), let h = UInt32(exactly: height), w > 0, h > 0,
              let active = currentResolutionReceipt(bridge: bridge)?.active else {
            showTransientToast("尚未取得活动屏信息，请稍候")
            return
        }
        if dimensionsMatch(active.width, active.height, w, h) {
            showTransientToast("当前分辨率为 \(w)×\(h)")
            return
        }
        selectedResolution = spec
        beginResolutionRequest(mode: "manual", command: "\(active.index):\(width)x\(height)",
                               loadingText: "正在切换分辨率...",
                               manualTarget: (active.index, w, h), bridge: bridge)
    }

    func showTransientToast(_ msg: String, duration: TimeInterval = 2.0) {
        inlineToast = msg
        let effectiveDuration = msg.count >= 26 ? max(duration, 4.5) : duration
        DispatchQueue.main.asyncAfter(deadline: .now() + effectiveDuration) { [weak self] in
            if self?.inlineToast == msg {
                self?.inlineToast = nil
            }
        }
    }

    func showControlNudge(_ fromName: String) {
        let clean = fromName.trimmingCharacters(in: .whitespacesAndNewlines)
        let label = "\(clean.isEmpty ? "另一台设备" : clean) 想控制此设备"
        controlNudgeBanner = label
        UIImpactFeedbackGenerator(style: .medium).impactOccurred()
        DispatchQueue.main.asyncAfter(deadline: .now() + 6.0) { [weak self] in
            if self?.controlNudgeBanner == label {
                self?.controlNudgeBanner = nil
            }
        }
    }

    private func mouseControlPosKey(_ id: IOSMouseControlId, isLandscape: Bool) -> String {
        "qlink.mouse.pos.\(isLandscape ? "land" : "port").\(id.rawValue)"
    }

    func defaultMouseControlPosition(for id: IOSMouseControlId, isLandscape: Bool, isPad: Bool = false) -> CGPoint {
        if isLandscape && isPad {
            // iPad 4:3 / 10:7 landscape: keep buttons tucked along bottom/right ergonomic edges
            // so they never float directly over the center desktop editing area.
            switch id {
            case .left: return CGPoint(x: 0.36, y: 0.90)
            case .right: return CGPoint(x: 0.45, y: 0.90)
            case .middle: return CGPoint(x: 0.85, y: 0.56)
            case .scroll: return CGPoint(x: 0.92, y: 0.56)
            }
        }
        switch (isLandscape, id) {
        // Portrait: symmetrically aligned inside the bottom black bar below the 16:9 remote desktop
        // and cleanly above the bottom action bar (never overlaps bottom-right desktop taskbar icons).
        case (false, .left): return CGPoint(x: 0.20, y: 0.82)
        case (false, .middle): return CGPoint(x: 0.40, y: 0.82)
        case (false, .right): return CGPoint(x: 0.60, y: 0.82)
        case (false, .scroll): return CGPoint(x: 0.80, y: 0.82)
        // Landscape (iPhone): right-thumb ergonomic cluster clear of the right action rail and trailing safe area.
        case (true, .left): return CGPoint(x: 0.50, y: 0.82)
        case (true, .right): return CGPoint(x: 0.62, y: 0.82)
        case (true, .middle): return CGPoint(x: 0.72, y: 0.56)
        case (true, .scroll): return CGPoint(x: 0.82, y: 0.56)
        }
    }

    func mouseControlPosition(for id: IOSMouseControlId, isLandscape: Bool, isPad: Bool = false) -> CGPoint {
        let key = mouseControlPosKey(id, isLandscape: isLandscape)
        if let arr = defaults.array(forKey: key) as? [Double], arr.count == 2 {
            return CGPoint(
                x: min(0.96, max(0.04, arr[0])),
                y: min(0.96, max(0.06, arr[1]))
            )
        }
        return defaultMouseControlPosition(for: id, isLandscape: isLandscape, isPad: isPad)
    }

    func setMouseControlPosition(_ pt: CGPoint, for id: IOSMouseControlId, isLandscape: Bool) {
        let nx = Double(min(0.96, max(0.04, pt.x)))
        let ny = Double(min(0.96, max(0.06, pt.y)))
        defaults.set([nx, ny], forKey: mouseControlPosKey(id, isLandscape: isLandscape))
        mouseControlPosVersion &+= 1
    }

    func resetMouseButtonPositions() {
        for id in IOSMouseControlId.allCases {
            defaults.removeObject(forKey: mouseControlPosKey(id, isLandscape: false))
            defaults.removeObject(forKey: mouseControlPosKey(id, isLandscape: true))
        }
        mouseControlPosVersion &+= 1
    }

    func triggerHapticClick() {
        guard keyClickHaptic else { return }
        UIImpactFeedbackGenerator(style: .light).impactOccurred()
    }

    func triggerHapticSelection() {
        guard keyClickHaptic else { return }
        UISelectionFeedbackGenerator().selectionChanged()
    }

    func triggerHapticLock() {
        guard keyClickHaptic else { return }
        UIImpactFeedbackGenerator(style: .medium).impactOccurred()
    }

    func triggerHapticSuccess() {
        guard keyClickHaptic else { return }
        let gen = UINotificationFeedbackGenerator()
        gen.prepare()
        gen.notificationOccurred(.success)
    }
}
