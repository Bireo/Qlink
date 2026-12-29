#if os(macOS)
import AppKit
import ApplicationServices
import AudioToolbox
import AVFoundation
import CoreAudio
import CoreGraphics
import Darwin
import Foundation
import IOKit.pwr_mgt
import Metal
import Security
import ServiceManagement

enum MacPrivacyPane: String, CaseIterable, Identifiable {
    case screenCapture = "Privacy_ScreenCapture"
    case accessibility = "Privacy_Accessibility"
    case inputMonitoring = "Privacy_ListenEvent"
    case localNetwork = "Privacy_LocalNetwork"
    case microphone = "Privacy_Microphone"
    case automation = "Privacy_Automation"
    case filesAndFolders = "Privacy_FilesAndFolders"
    case loginItems = "LoginItems"

    var id: String { rawValue }

    var settingsURL: URL? {
        switch self {
        case .loginItems:
            return URL(string: "x-apple.systempreferences:com.apple.LoginItems-Settings.extension")
        default:
            return URL(string: "x-apple.systempreferences:com.apple.preference.security?\(rawValue)")
        }
    }
}

enum MacAutomationStatus: Equatable {
    case granted
    case notDetermined
    case denied
    case targetUnavailable

    var isGranted: Bool { self == .granted }

    var displayLabel: String {
        switch self {
        case .granted: return "已授权"
        case .notDetermined: return "未请求（点击弹窗授权）"
        case .denied: return "已拒绝（前往系统设置开启）"
        case .targetUnavailable: return "待唤醒 System Events"
        }
    }
}

enum MacAutostartStatus: Equatable {
    case enabled
    case notRegistered
    case requiresApproval
    case unavailable(String)

    var isEnabled: Bool {
        if case .enabled = self { return true }
        return false
    }

    var displayLabel: String {
        switch self {
        case .enabled:
            return "已开启开机自启"
        case .notRegistered:
            return "未开启"
        case .requiresApproval:
            return "需在「系统设置 → 通用 → 登录项」中手动允许"
        case .unavailable(let reason):
            return reason.isEmpty ? "当前不可用" : reason
        }
    }
}

struct MacFileAccessReport: Equatable {
    let rootPath: String
    let rootReadable: Bool
    let rootWritable: Bool
    let restrictedFolders: [String]
    let warningMessage: String?
}

struct MacHardwareSnapshot: Equatable {
    let cpu: String
    let cpuCores: Int
    let gpu: String
    let ramGb: Int
    let osVersion: String
    let screen: String
    let lanIp: String
    let primaryMac: String
    let interfaces: [LocalNetworkInterface]

    func toDictionary() -> [String: Any] {
        var dict: [String: Any] = [
            "cpu": cpu,
            "cpu_cores": cpuCores,
            "gpu": gpu,
            "ram_gb": ramGb,
            "os_version": osVersion,
            "screen": screen,
        ]
        if !lanIp.isEmpty {
            dict["lan_ip"] = lanIp
        }
        if !primaryMac.isEmpty {
            dict["mac_address"] = primaryMac
        }
        return dict
    }
}

struct MacUnlockCredential: Equatable {
    let deviceId: String
    let username: String
    let password: String
}

struct MacSystemServiceError: LocalizedError, Equatable {
    let message: String
    let suggestedPane: MacPrivacyPane?

    init(_ message: String, suggestedPane: MacPrivacyPane? = nil) {
        self.message = message
        self.suggestedPane = suggestedPane
    }

    var errorDescription: String? { message }
}

/// Centralized macOS system integration layer:
/// - Real-time TCC checks & System Settings deep links (Screen Recording, Accessibility, Microphone, Files, Automation)
/// - Lock screen (`SACLockScreenImmediate` + fallbacks), display power, CoreAudio mute, `IOPMAssertion` prevent sleep
/// - `SMAppService.mainApp` autostart, `NSAppleScript` reboot/shutdown, app launch & Activity Monitor
/// - Hardware/GPU/LAN/MAC/`installed_apps`/wallpaper telemetry & Keychain remote unlock credentials
final class MacSystemServices {
    static let shared = MacSystemServices()

    static let screenRecordingRestartHint = "授权屏幕录制后，需退出并重新启动 Qlink 才能生效（每次本地重编译签名变更后也需重新授权）。"

    private let lock = NSLock()
    private var sleepAssertionID: IOPMAssertionID = 0
    private var hasSleepAssertion: Bool = false
    private var sleepActivityToken: NSObjectProtocol?

    private static let keychainService = "io.qlink.macos.unlock-credentials"

    private init() {}

    deinit {
        _ = setPreventSleep(false)
    }

    // MARK: - TCC Permissions & System Settings Deep Links

    func isScreenRecordingGranted() -> Bool {
        CGPreflightScreenCaptureAccess()
    }

    /// Silent check only: never calls `SCShareableContent.excludingDesktopWindows(...)` here,
    /// as macOS 15+ Sequoia treats ScreenCaptureKit enumeration as an active capture prompt.
    func probeScreenRecordingLive() async -> Bool {
        CGPreflightScreenCaptureAccess()
    }

    func isInputMonitoringGranted() -> Bool {
        CGPreflightListenEventAccess()
    }

    @discardableResult
    func requestInputMonitoringPermission(openSettings: Bool = true) -> Bool {
        let granted = CGRequestListenEventAccess()
        if openSettings {
            openSystemPrivacyPane(.inputMonitoring)
        }
        return granted
    }

    func automationStatusForSystemEvents() -> MacAutomationStatus {
        let targetBundleId = "com.apple.systemevents"
        var targetDesc = AEDesc()
        let status = targetBundleId.withCString { cStr -> OSErr in
            AECreateDesc(
                DescType(typeApplicationBundleID),
                cStr,
                strlen(cStr),
                &targetDesc
            )
        }
        guard status == noErr else { return .targetUnavailable }
        defer { AEDisposeDesc(&targetDesc) }

        let perm = AEDeterminePermissionToAutomateTarget(
            &targetDesc,
            AEEventClass(typeWildCard),
            AEEventID(typeWildCard),
            false
        )
        switch perm {
        case noErr:
            return .granted
        case OSStatus(errAEEventWouldRequireUserConsent):
            return .notDetermined
        case OSStatus(errAEEventNotPermitted):
            return .denied
        case OSStatus(procNotFound):
            return .notDetermined
        default:
            return .notDetermined
        }
    }

    func requestAutomationPermissionForSystemEvents(
        openSettingsIfDenied: Bool = true,
        completion: ((MacAutomationStatus) -> Void)? = nil
    ) {
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            guard let self else { return }
            // Ensure System Events is running so AEDeterminePermissionToAutomateTarget triggers the native consent prompt
            if let sysEventsUrl = NSWorkspace.shared.urlForApplication(withBundleIdentifier: "com.apple.systemevents") {
                let cfg = NSWorkspace.OpenConfiguration()
                cfg.activates = false
                cfg.hides = true
                let sem = DispatchSemaphore(value: 0)
                NSWorkspace.shared.openApplication(at: sysEventsUrl, configuration: cfg) { _, _ in
                    sem.signal()
                }
                _ = sem.wait(timeout: .now() + 2.0)
            }

            let targetBundleId = "com.apple.systemevents"
            var targetDesc = AEDesc()
            let createStatus = targetBundleId.withCString { cStr -> OSErr in
                AECreateDesc(
                    DescType(typeApplicationBundleID),
                    cStr,
                    strlen(cStr),
                    &targetDesc
                )
            }
            var finalStatus: MacAutomationStatus = .targetUnavailable
            if createStatus == noErr {
                defer { AEDisposeDesc(&targetDesc) }
                let perm = AEDeterminePermissionToAutomateTarget(
                    &targetDesc,
                    AEEventClass(typeWildCard),
                    AEEventID(typeWildCard),
                    true
                )
                switch perm {
                case noErr:
                    finalStatus = .granted
                case OSStatus(errAEEventNotPermitted):
                    finalStatus = .denied
                case OSStatus(errAEEventWouldRequireUserConsent):
                    finalStatus = .notDetermined
                default:
                    // Fallback harmless AppleScript query to guarantee TCC registration
                    var errDict: NSDictionary?
                    let script = NSAppleScript(source: "tell application \"System Events\" to get name")
                    _ = script?.executeAndReturnError(&errDict)
                    finalStatus = self.automationStatusForSystemEvents()
                }
            }
            DispatchQueue.main.async {
                if finalStatus == .denied && openSettingsIfDenied {
                    self.openSystemPrivacyPane(.automation)
                }
                completion?(finalStatus)
            }
        }
    }

    func codeSignatureDiagnostics() -> (isAdHoc: Bool, bundlePath: String) {
        let bundlePath = Bundle.main.bundlePath
        var selfCode: SecCode?
        guard SecCodeCopySelf([], &selfCode) == errSecSuccess, let code = selfCode else {
            return (true, bundlePath)
        }
        var staticCode: SecStaticCode?
        guard SecCodeCopyStaticCode(code, [], &staticCode) == errSecSuccess, let sCode = staticCode else {
            return (true, bundlePath)
        }
        var infoRef: CFDictionary?
        guard SecCodeCopySigningInformation(sCode, SecCSFlags(rawValue: kSecCSSigningInformation), &infoRef) == errSecSuccess,
              let info = infoRef as? [String: Any] else {
            return (true, bundlePath)
        }
        let flags = (info[kSecCodeInfoFlags as String] as? UInt32) ?? 0
        let certs = info[kSecCodeInfoCertificates as String] as? [Any]
        let isAdHoc = ((flags & 0x0002) != 0) || (certs == nil || certs?.isEmpty == true)
        return (isAdHoc, bundlePath)
    }

    func relaunchApp() {
        let bundleURL = Bundle.main.bundleURL
        let config = NSWorkspace.OpenConfiguration()
        config.createsNewApplicationInstance = true
        NSWorkspace.shared.openApplication(at: bundleURL, configuration: config) { _, _ in
            DispatchQueue.main.async {
                NSApp.terminate(nil)
            }
        }
    }

    @discardableResult
    func requestScreenRecordingPermission(openSettings: Bool = true) -> Bool {
        let granted = CGRequestScreenCaptureAccess()
        if openSettings {
            openSystemPrivacyPane(.screenCapture)
        }
        return granted
    }

    func isAccessibilityGranted() -> Bool {
        let options = [kAXTrustedCheckOptionPrompt.takeUnretainedValue() as String: false] as CFDictionary
        return AXIsProcessTrustedWithOptions(options)
    }

    @discardableResult
    func requestAccessibilityPermission(prompt: Bool = true, openSettings: Bool = true) -> Bool {
        let options = [kAXTrustedCheckOptionPrompt.takeUnretainedValue() as String: prompt] as CFDictionary
        let trusted = AXIsProcessTrustedWithOptions(options)
        if openSettings {
            openSystemPrivacyPane(.accessibility)
        }
        return trusted
    }

    func microphoneAuthorizationStatus() -> AVAuthorizationStatus {
        AVCaptureDevice.authorizationStatus(for: .audio)
    }

    func requestMicrophonePermission(openSettingsIfDenied: Bool = true, completion: ((Bool) -> Void)? = nil) {
        let current = microphoneAuthorizationStatus()
        switch current {
        case .authorized:
            completion?(true)
        case .notDetermined:
            AVCaptureDevice.requestAccess(for: .audio) { granted in
                DispatchQueue.main.async {
                    completion?(granted)
                }
            }
        case .denied, .restricted:
            if openSettingsIfDenied {
                openSystemPrivacyPane(.microphone)
            }
            completion?(false)
        @unknown default:
            completion?(false)
        }
    }

    /// Passive metadata check only: never enumerates Desktop/Documents/Downloads via
    /// `contentsOfDirectory`, which triggers 3 separate macOS TCC folder prompts on launch.
    func probeFileAccessStatus(rootPath: String? = nil) -> MacFileAccessReport {
        let fm = FileManager.default
        let home = fm.homeDirectoryForCurrentUser.path
        let targetRoot = (rootPath?.trimmingCharacters(in: .whitespacesAndNewlines)).flatMap { $0.isEmpty ? nil : $0 } ?? home
        let rootReadable = fm.isReadableFile(atPath: targetRoot)
        let rootWritable = fm.isWritableFile(atPath: targetRoot)

        let warning: String?
        if !rootReadable {
            warning = "当前无法读取文件传输根目录（\(targetRoot)），请在「系统设置 → 隐私与安全性 → 文件与文件夹」授权访问。"
        } else if !rootWritable {
            warning = "当前文件传输根目录（\(targetRoot)）为只读，远控上传文件将无法写入。"
        } else {
            warning = nil
        }

        return MacFileAccessReport(
            rootPath: targetRoot,
            rootReadable: rootReadable,
            rootWritable: rootWritable,
            restrictedFolders: [],
            warningMessage: warning
        )
    }

    /// Detects POSIX EPERM/EACCES, Cocoa read/write permission-denied errors, or Rust FFI EPERM/EACCES strings.
    static func isFilePermissionDeniedError(_ error: Error) -> Bool {
        let nsErr = error as NSError
        if nsErr.domain == NSPOSIXErrorDomain && (nsErr.code == Int(EPERM) || nsErr.code == Int(EACCES)) {
            return true
        }
        if nsErr.domain == NSCocoaErrorDomain && (nsErr.code == NSFileReadNoPermissionError || nsErr.code == NSFileWriteNoPermissionError) {
            return true
        }
        if let underlying = nsErr.userInfo[NSUnderlyingErrorKey] as? NSError,
           isFilePermissionDeniedError(underlying) {
            return true
        }
        let lower = nsErr.localizedDescription.lowercased()
        return lower.contains("operation not permitted")
            || lower.contains("permission denied")
            || lower.contains("os error 1)")
            || lower.contains("os error 13)")
            || lower.contains("eperm")
            || lower.contains("eacces")
    }

    /// Lazily builds a user-facing macOS Files & Folders TCC warning only when an actual
    /// file-transfer or folder-access action encounters EPERM / EACCES.
    static func filePermissionWarning(for error: Error, path: String) -> String? {
        guard isFilePermissionDeniedError(error) else { return nil }
        let label = friendlyFolderLabel(for: path)
        return "系统拒绝访问「\(label)」（权限不足），请在「系统设置 → 隐私与安全性 → 文件与文件夹」中允许 Qlink 访问后重试。"
    }

    private static func friendlyFolderLabel(for path: String) -> String {
        let home = FileManager.default.homeDirectoryForCurrentUser.path
        let stdPath = (path as NSString).standardizingPath
        let stdHome = (home as NSString).standardizingPath
        let map: [(String, String)] = [
            ((stdHome as NSString).appendingPathComponent("Desktop"), "桌面"),
            ((stdHome as NSString).appendingPathComponent("Documents"), "文稿"),
            ((stdHome as NSString).appendingPathComponent("Downloads"), "下载"),
        ]
        for (prefix, title) in map {
            if stdPath == prefix || stdPath.hasPrefix(prefix + "/") {
                return title
            }
        }
        let base = (stdPath as NSString).lastPathComponent
        return base.isEmpty ? stdPath : base
    }

    func openSystemPrivacyPane(_ pane: MacPrivacyPane) {
        guard let url = pane.settingsURL else { return }
        DispatchQueue.main.async {
            if !NSWorkspace.shared.open(url) {
                if let fallback = URL(string: "x-apple.systempreferences:com.apple.preference.security") {
                    _ = NSWorkspace.shared.open(fallback)
                }
            }
        }
    }

    // MARK: - Lock Screen & Display Power

    private static var loginFrameworkHandle: UnsafeMutableRawPointer? = {
        dlopen("/System/Library/PrivateFrameworks/login.framework/Versions/A/login", RTLD_LAZY)
    }()

    @discardableResult
    func lockScreen() -> Result<Void, MacSystemServiceError> {
        // 1. Preferred: SACLockScreenImmediate in Apple's login.framework (safe dlopen/dlsym probe)
        if let handle = Self.loginFrameworkHandle,
           let sym = dlsym(handle, "SACLockScreenImmediate") {
            typealias LockFn = @convention(c) () -> Void
            let lockFn = unsafeBitCast(sym, to: LockFn.self)
            lockFn()
            return .success(())
        }

        // 2. Fallback: CGSession -suspend
        let cgSessionPath = "/System/Library/CoreServices/Menu Extras/User.menu/Contents/Resources/CGSession"
        if FileManager.default.isExecutableFile(atPath: cgSessionPath) {
            let task = Process()
            task.executableURL = URL(fileURLWithPath: cgSessionPath)
            task.arguments = ["-suspend"]
            do {
                try task.run()
                task.waitUntilExit()
                if task.terminationStatus == 0 {
                    return .success(())
                }
            } catch {
                // fall through to pmset
            }
        }

        // 3. Final fallback: sleep display (locks if macOS requires password immediately after display sleep)
        if turnOffMonitor() {
            return .success(())
        }
        return .failure(MacSystemServiceError("无法锁定 macOS 屏幕，请检查系统权限设置。"))
    }

    @discardableResult
    func turnOffMonitor() -> Bool {
        let task = Process()
        task.executableURL = URL(fileURLWithPath: "/usr/bin/pmset")
        task.arguments = ["displaysleepnow"]
        do {
            try task.run()
            task.waitUntilExit()
            return task.terminationStatus == 0
        } catch {
            return false
        }
    }

    @discardableResult
    func wakeMonitor() -> Bool {
        var assertionID: IOPMAssertionID = 0
        let res = IOPMAssertionDeclareUserActivity(
            "Qlink wake display" as CFString,
            kIOPMUserActiveLocal,
            &assertionID
        )
        return res == kIOReturnSuccess
    }

    // MARK: - CoreAudio System Output Mute

    private func defaultOutputAudioDeviceID() -> AudioDeviceID? {
        var deviceID = AudioDeviceID(kAudioObjectUnknown)
        var size = UInt32(MemoryLayout<AudioDeviceID>.size)
        var addr = AudioObjectPropertyAddress(
            mSelector: kAudioHardwarePropertyDefaultOutputDevice,
            mScope: kAudioObjectPropertyScopeGlobal,
            mElement: kAudioObjectPropertyElementMain
        )
        let status = AudioObjectGetPropertyData(
            AudioObjectID(kAudioObjectSystemObject),
            &addr,
            0,
            nil,
            &size,
            &deviceID
        )
        guard status == noErr, deviceID != AudioDeviceID(kAudioObjectUnknown) else {
            return nil
        }
        return deviceID
    }

    func isSystemMuted() -> Bool {
        guard let deviceID = defaultOutputAudioDeviceID() else { return false }
        for element: AudioObjectPropertyElement in [kAudioObjectPropertyElementMain, 1, 2] {
            var addr = AudioObjectPropertyAddress(
                mSelector: kAudioDevicePropertyMute,
                mScope: kAudioObjectPropertyScopeOutput,
                mElement: element
            )
            if AudioObjectHasProperty(deviceID, &addr) {
                var muted: UInt32 = 0
                var size = UInt32(MemoryLayout<UInt32>.size)
                if AudioObjectGetPropertyData(deviceID, &addr, 0, nil, &size, &muted) == noErr {
                    return muted != 0
                }
            }
        }
        return false
    }

    @discardableResult
    func setSystemMuted(_ muted: Bool) -> Bool {
        guard let deviceID = defaultOutputAudioDeviceID() else { return false }
        var val: UInt32 = muted ? 1 : 0
        let size = UInt32(MemoryLayout<UInt32>.size)
        var anySet = false

        var masterAddr = AudioObjectPropertyAddress(
            mSelector: kAudioDevicePropertyMute,
            mScope: kAudioObjectPropertyScopeOutput,
            mElement: kAudioObjectPropertyElementMain
        )
        var settable = DarwinBoolean(false)
        if AudioObjectHasProperty(deviceID, &masterAddr),
           AudioObjectIsPropertySettable(deviceID, &masterAddr, &settable) == noErr,
           settable.boolValue {
            if AudioObjectSetPropertyData(deviceID, &masterAddr, 0, nil, size, &val) == noErr {
                anySet = true
            }
        }

        if !anySet {
            for ch: AudioObjectPropertyElement in [1, 2] {
                var chAddr = AudioObjectPropertyAddress(
                    mSelector: kAudioDevicePropertyMute,
                    mScope: kAudioObjectPropertyScopeOutput,
                    mElement: ch
                )
                var chSettable = DarwinBoolean(false)
                if AudioObjectHasProperty(deviceID, &chAddr),
                   AudioObjectIsPropertySettable(deviceID, &chAddr, &chSettable) == noErr,
                   chSettable.boolValue {
                    if AudioObjectSetPropertyData(deviceID, &chAddr, 0, nil, size, &val) == noErr {
                        anySet = true
                    }
                }
            }
        }
        return anySet
    }

    // MARK: - Prevent System Sleep (IOPMAssertion)

    func isPreventSleepEnabled() -> Bool {
        lock.lock()
        defer { lock.unlock() }
        return hasSleepAssertion
    }

    @discardableResult
    func setPreventSleep(_ enabled: Bool) -> Bool {
        lock.lock()
        defer { lock.unlock() }
        if enabled {
            if !hasSleepAssertion {
                var id: IOPMAssertionID = 0
                let status = IOPMAssertionCreateWithName(
                    kIOPMAssertionTypePreventUserIdleSystemSleep as CFString,
                    IOPMAssertionLevel(kIOPMAssertionLevelOn),
                    "Qlink 阻止系统休眠以保持远程连接在线" as CFString,
                    &id
                )
                guard status == kIOReturnSuccess else {
                    return false
                }
                sleepAssertionID = id
                hasSleepAssertion = true
            }
            if sleepActivityToken == nil {
                sleepActivityToken = ProcessInfo.processInfo.beginActivity(
                    options: [
                        .idleSystemSleepDisabled,
                        .suddenTerminationDisabled,
                        .automaticTerminationDisabled,
                    ],
                    reason: "Qlink 阻止系统休眠与 App Nap 以保持远程连接在线"
                )
            }
            return true
        } else {
            if let token = sleepActivityToken {
                ProcessInfo.processInfo.endActivity(token)
                sleepActivityToken = nil
            }
            if hasSleepAssertion {
                let status = IOPMAssertionRelease(sleepAssertionID)
                sleepAssertionID = 0
                hasSleepAssertion = false
                return status == kIOReturnSuccess
            }
            return true
        }
    }

    // MARK: - Autostart (SMAppService)

    func autostartStatus() -> MacAutostartStatus {
        let status = SMAppService.mainApp.status
        switch status {
        case .enabled:
            return .enabled
        case .notRegistered:
            return .notRegistered
        case .requiresApproval:
            return .requiresApproval
        case .notFound:
            return .unavailable("未找到主应用登录项服务（请从打包后的 Qlink.app 启动）")
        @unknown default:
            return .notRegistered
        }
    }

    @discardableResult
    func setAutostartEnabled(_ enabled: Bool) -> Result<MacAutostartStatus, MacSystemServiceError> {
        do {
            if enabled {
                try SMAppService.mainApp.register()
            } else {
                try SMAppService.mainApp.unregister()
            }
            let st = autostartStatus()
            if enabled && st == .requiresApproval {
                openSystemPrivacyPane(.loginItems)
            }
            return .success(st)
        } catch {
            let st = autostartStatus()
            let nsErr = error as NSError
            if st == .requiresApproval {
                openSystemPrivacyPane(.loginItems)
                return .success(.requiresApproval)
            }
            return .failure(MacSystemServiceError("开机自启设置失败：\(nsErr.localizedDescription)", suggestedPane: .loginItems))
        }
    }

    // MARK: - Reboot / Shutdown / App Launching

    @discardableResult
    func rebootHost() -> Result<Void, MacSystemServiceError> {
        executeSystemEventsScript(
            "tell application \"System Events\" to restart",
            actionName: "重启电脑"
        )
    }

    @discardableResult
    func shutdownHost() -> Result<Void, MacSystemServiceError> {
        executeSystemEventsScript(
            "tell application \"System Events\" to shut down",
            actionName: "关机"
        )
    }

    private func executeSystemEventsScript(_ source: String, actionName: String) -> Result<Void, MacSystemServiceError> {
        guard let script = NSAppleScript(source: source) else {
            return .failure(MacSystemServiceError("无法构造系统控制脚本（\(actionName)）"))
        }
        var errInfo: NSDictionary?
        _ = script.executeAndReturnError(&errInfo)
        if let errInfo {
            let errNum = (errInfo[NSAppleScript.errorNumber] as? NSNumber)?.intValue ?? 0
            let rawMsg = (errInfo[NSAppleScript.errorMessage] as? String) ?? "未知 AppleScript 错误"
            if errNum == -1743 {
                return .failure(
                    MacSystemServiceError(
                        "缺少 macOS 自动化控制权限，无法执行\(actionName)。请前往「系统设置 → 隐私与安全性 → 自动化」允许 Qlink 控制「System Events」。",
                        suggestedPane: .automation
                    )
                )
            }
            return .failure(
                MacSystemServiceError(
                    "执行\(actionName)失败（code=\(errNum)）：\(rawMsg)。如因权限受限，请在「隐私与安全性 → 自动化」授权 System Events。",
                    suggestedPane: .automation
                )
            )
        }
        return .success(())
    }

    @discardableResult
    func openActivityMonitor() -> Bool {
        let candidates = [
            "/System/Applications/Utilities/Activity Monitor.app",
            "/Applications/Utilities/Activity Monitor.app",
        ]
        for path in candidates where FileManager.default.fileExists(atPath: path) {
            if case .success = launchApplication(identifierOrPath: path) {
                return true
            }
        }
        if case .success = launchApplication(identifierOrPath: "com.apple.ActivityMonitor") {
            return true
        }
        return false
    }

    @discardableResult
    func launchApplication(identifierOrPath: String) -> Result<Void, MacSystemServiceError> {
        let raw = identifierOrPath.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !raw.isEmpty else {
            return .failure(MacSystemServiceError("未指定要启动的应用路径或名称"))
        }

        // Reject shell metacharacters; never pass user input to shell
        let normalizedKey = raw.lowercased()
        let presetPaths: [String: String] = [
            "terminal": "/System/Applications/Utilities/Terminal.app",
            "cmd": "/System/Applications/Utilities/Terminal.app",
            "powershell": "/System/Applications/Utilities/Terminal.app",
            "finder": "/System/Library/CoreServices/Finder.app",
            "explorer": "/System/Library/CoreServices/Finder.app",
            "activity_monitor": "/System/Applications/Utilities/Activity Monitor.app",
            "taskmgr": "/System/Applications/Utilities/Activity Monitor.app",
            "safari": "/Applications/Safari.app",
            "settings": "/System/Applications/System Settings.app",
            "system_settings": "/System/Applications/System Settings.app",
        ]

        let resolvedTarget = presetPaths[normalizedKey] ?? raw
        let fm = FileManager.default
        let config = NSWorkspace.OpenConfiguration()
        config.activates = true

        // 1. Direct file path (e.g. /Applications/Safari.app)
        if resolvedTarget.hasPrefix("/") || resolvedTarget.hasPrefix("~") {
            let expanded = (resolvedTarget as NSString).expandingTildeInPath
            if fm.fileExists(atPath: expanded) {
                let url = URL(fileURLWithPath: expanded)
                var openErr: Error?
                let sem = DispatchSemaphore(value: 0)
                NSWorkspace.shared.openApplication(at: url, configuration: config) { _, err in
                    openErr = err
                    sem.signal()
                }
                _ = sem.wait(timeout: .now() + 2.5)
                if let openErr {
                    return .failure(MacSystemServiceError("启动应用失败：\(openErr.localizedDescription)"))
                }
                return .success(())
            }
        }

        // 2. Bundle identifier (e.g. com.apple.Terminal)
        if resolvedTarget.contains("."),
           let appUrl = NSWorkspace.shared.urlForApplication(withBundleIdentifier: resolvedTarget) {
            var openErr: Error?
            let sem = DispatchSemaphore(value: 0)
            NSWorkspace.shared.openApplication(at: appUrl, configuration: config) { _, err in
                openErr = err
                sem.signal()
            }
            _ = sem.wait(timeout: .now() + 2.5)
            if let openErr {
                return .failure(MacSystemServiceError("启动应用失败：\(openErr.localizedDescription)"))
            }
            return .success(())
        }

        // 3. Search installed apps by display name or .app filename
        let apps = scanInstalledApps(limit: 200)
        if let match = apps.first(where: {
            $0.name.caseInsensitiveCompare(resolvedTarget) == .orderedSame
                || (($0.target as NSString).lastPathComponent as NSString).deletingPathExtension.caseInsensitiveCompare(resolvedTarget) == .orderedSame
        }) {
            let url = URL(fileURLWithPath: match.target)
            var openErr: Error?
            let sem = DispatchSemaphore(value: 0)
            NSWorkspace.shared.openApplication(at: url, configuration: config) { _, err in
                openErr = err
                sem.signal()
            }
            _ = sem.wait(timeout: .now() + 2.5)
            if let openErr {
                return .failure(MacSystemServiceError("启动应用失败：\(openErr.localizedDescription)"))
            }
            return .success(())
        }

        return .failure(MacSystemServiceError("未在系统中找到应用「\(raw)」"))
    }

    // MARK: - Host Hardware, Installed Apps & Wallpaper Collection

    func collectHardwareSnapshot() -> MacHardwareSnapshot {
        let cpuBrand = sysctlString("machdep.cpu.brand_string") ?? "Apple Silicon / Mac"
        let cores = ProcessInfo.processInfo.processorCount
        let cpuText = cpuBrand.contains("核") ? cpuBrand : "\(cpuBrand) (\(cores) 核)"
        let memGb = max(1, Int((Double(ProcessInfo.processInfo.physicalMemory) / 1_073_741_824.0).rounded()))
        let gpuName = MTLCreateSystemDefaultDevice()?.name ?? "macOS GPU"

        let ver = ProcessInfo.processInfo.operatingSystemVersion
        let osVer = "macOS \(ver.majorVersion).\(ver.minorVersion).\(ver.patchVersion)"

        let screenStr: String
        if let s = NSScreen.main ?? NSScreen.screens.first {
            let w = Int((s.frame.width * s.backingScaleFactor).rounded())
            let h = Int((s.frame.height * s.backingScaleFactor).rounded())
            screenStr = "\(w)×\(h)"
        } else {
            screenStr = "1920×1080"
        }

        let interfaces = QlinkBridge.getLocalMacAddresses()
        let preferredIf = interfaces.first(where: { $0.is_physical && !$0.ip.isEmpty })
            ?? interfaces.first(where: { !$0.ip.isEmpty })
        let lanIp = preferredIf?.ip ?? fallbackLocalIPv4()
        let primaryMac = preferredIf?.mac ?? interfaces.first(where: { !$0.mac.isEmpty })?.mac ?? ""

        return MacHardwareSnapshot(
            cpu: cpuText,
            cpuCores: cores,
            gpu: gpuName,
            ramGb: memGb,
            osVersion: osVer,
            screen: screenStr,
            lanIp: lanIp,
            primaryMac: primaryMac,
            interfaces: interfaces
        )
    }

    func collectHardwareInfo() -> [String: Any] {
        collectHardwareSnapshot().toDictionary()
    }

    func scanInstalledApps(limit: Int = 80) -> [InstalledDesktopApp] {
        let fm = FileManager.default
        let homeApps = (NSHomeDirectory() as NSString).appendingPathComponent("Applications")
        let searchRoots = [
            "/Applications",
            homeApps,
            "/System/Applications",
            "/System/Applications/Utilities",
        ]

        var seenPaths = Set<String>()
        var results: [InstalledDesktopApp] = []

        for root in searchRoots {
            guard let items = try? fm.contentsOfDirectory(atPath: root) else { continue }
            for item in items.sorted() {
                guard item.hasSuffix(".app") else { continue }
                let fullPath = (root as NSString).appendingPathComponent(item)
                guard !seenPaths.contains(fullPath) else { continue }
                seenPaths.insert(fullPath)

                let bundle = Bundle(path: fullPath)
                let displayName = (bundle?.object(forInfoDictionaryKey: "CFBundleDisplayName") as? String)
                    ?? (bundle?.object(forInfoDictionaryKey: "CFBundleName") as? String)
                    ?? (item as NSString).deletingPathExtension
                let cleanName = displayName.trimmingCharacters(in: .whitespacesAndNewlines)
                let finalName = cleanName.isEmpty ? (item as NSString).deletingPathExtension : cleanName
                results.append(InstalledDesktopApp(name: finalName, target: fullPath, icon: nil))
                if results.count >= limit {
                    return results
                }
            }
        }
        return results
    }

    func captureWallpaperBase64(maxWidth: Int = 768, maxHeight: Int = 432) -> String? {
        let screen = NSScreen.main ?? NSScreen.screens.first
        guard let screen,
              let url = NSWorkspace.shared.desktopImageURL(for: screen),
              let src = NSImage(contentsOf: url) else {
            return nil
        }
        let srcSize = src.size
        guard srcSize.width > 1, srcSize.height > 1 else { return nil }

        let targetSize = NSSize(width: CGFloat(maxWidth), height: CGFloat(maxHeight))
        guard let rep = NSBitmapImageRep(
            bitmapDataPlanes: nil,
            pixelsWide: maxWidth,
            pixelsHigh: maxHeight,
            bitsPerSample: 8,
            samplesPerPixel: 4,
            hasAlpha: true,
            isPlanar: false,
            colorSpaceName: .deviceRGB,
            bytesPerRow: 0,
            bitsPerPixel: 0
        ) else {
            return nil
        }
        rep.size = targetSize

        NSGraphicsContext.saveGraphicsState()
        NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: rep)
        NSGraphicsContext.current?.imageInterpolation = .high

        let scale = max(targetSize.width / srcSize.width, targetSize.height / srcSize.height)
        let drawW = srcSize.width * scale
        let drawH = srcSize.height * scale
        let drawRect = NSRect(
            x: (targetSize.width - drawW) * 0.5,
            y: (targetSize.height - drawH) * 0.5,
            width: drawW,
            height: drawH
        )
        src.draw(in: drawRect, from: .zero, operation: .copy, fraction: 1.0)
        NSGraphicsContext.restoreGraphicsState()

        guard let jpeg = rep.representation(using: .jpeg, properties: [.compressionFactor: 0.78]) else {
            return nil
        }
        return "data:image/jpeg;base64," + jpeg.base64EncodedString()
    }

    // MARK: - Keychain Remote Auto-Unlock Credentials (for Windows Hosts)

    private static let autoUnlockPrefPrefix = "qlink.mac.autoUnlockEnabled."

    /// Reads the per-device auto-unlock toggle from UserDefaults (only a boolean flag;
    /// password always stays in macOS Keychain).
    func isAutoUnlockEnabled(deviceId: String) -> Bool {
        let cleanId = deviceId.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !cleanId.isEmpty else { return false }
        return UserDefaults.standard.bool(forKey: Self.autoUnlockPrefPrefix + cleanId)
    }

    func setAutoUnlockEnabled(_ enabled: Bool, deviceId: String) {
        let cleanId = deviceId.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !cleanId.isEmpty else { return }
        UserDefaults.standard.set(enabled, forKey: Self.autoUnlockPrefPrefix + cleanId)
    }

    func clearAutoUnlockEnabled(deviceId: String) {
        let cleanId = deviceId.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !cleanId.isEmpty else { return }
        UserDefaults.standard.removeObject(forKey: Self.autoUnlockPrefPrefix + cleanId)
    }

    @discardableResult
    func saveUnlockCredential(deviceId: String, username: String, password: String) -> Bool {
        let cleanId = deviceId.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !cleanId.isEmpty, !password.isEmpty else { return false }

        let payload: [String: String] = [
            "username": username.trimmingCharacters(in: .whitespacesAndNewlines),
            "password": password,
        ]
        guard let data = try? JSONSerialization.data(withJSONObject: payload) else {
            return false
        }

        _ = deleteUnlockCredential(deviceId: cleanId, clearPreference: false)

        let query: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: Self.keychainService,
            kSecAttrAccount as String: cleanId,
            kSecAttrAccessible as String: kSecAttrAccessibleWhenUnlockedThisDeviceOnly,
            kSecValueData as String: data,
        ]
        return SecItemAdd(query as CFDictionary, nil) == errSecSuccess
    }

    func loadUnlockCredential(deviceId: String) -> MacUnlockCredential? {
        let cleanId = deviceId.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !cleanId.isEmpty else { return nil }

        let query: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: Self.keychainService,
            kSecAttrAccount as String: cleanId,
            kSecReturnData as String: true,
            kSecMatchLimit as String: kSecMatchLimitOne,
        ]
        var result: AnyObject?
        let status = SecItemCopyMatching(query as CFDictionary, &result)
        guard status == errSecSuccess,
              let data = result as? Data,
              let obj = try? JSONSerialization.jsonObject(with: data) as? [String: String],
              let password = obj["password"], !password.isEmpty else {
            return nil
        }
        return MacUnlockCredential(
            deviceId: cleanId,
            username: obj["username"] ?? "",
            password: password
        )
    }

    func hasUnlockCredential(deviceId: String) -> Bool {
        let cleanId = deviceId.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !cleanId.isEmpty else { return false }

        // Query attributes only (omit kSecReturnData) so Ad-hoc builds never prompt Keychain
        // access dialogs just to check credential presence.
        let query: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: Self.keychainService,
            kSecAttrAccount as String: cleanId,
            kSecReturnAttributes as String: true,
            kSecMatchLimit as String: kSecMatchLimitOne,
        ]
        var result: AnyObject?
        return SecItemCopyMatching(query as CFDictionary, &result) == errSecSuccess
    }

    @discardableResult
    func deleteUnlockCredential(deviceId: String, clearPreference: Bool = true) -> Bool {
        let cleanId = deviceId.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !cleanId.isEmpty else { return false }
        if clearPreference {
            clearAutoUnlockEnabled(deviceId: cleanId)
        }
        let query: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: Self.keychainService,
            kSecAttrAccount as String: cleanId,
        ]
        let status = SecItemDelete(query as CFDictionary)
        return status == errSecSuccess || status == errSecItemNotFound
    }

    // MARK: - Helpers

    private func sysctlString(_ name: String) -> String? {
        var size = 0
        guard sysctlbyname(name, nil, &size, nil, 0) == 0, size > 1 else { return nil }
        var buf = [CChar](repeating: 0, count: size)
        guard sysctlbyname(name, &buf, &size, nil, 0) == 0 else { return nil }
        return String(cString: buf).trimmingCharacters(in: .whitespacesAndNewlines)
    }

    private func fallbackLocalIPv4() -> String {
        var ifaddr: UnsafeMutablePointer<ifaddrs>?
        guard getifaddrs(&ifaddr) == 0, let first = ifaddr else { return "" }
        defer { freeifaddrs(ifaddr) }

        var ptr: UnsafeMutablePointer<ifaddrs>? = first
        while let cur = ptr {
            let flags = Int32(cur.pointee.ifa_flags)
            let isUp = (flags & IFF_UP) != 0
            let isLoopback = (flags & IFF_LOOPBACK) != 0
            if isUp && !isLoopback, let sa = cur.pointee.ifa_addr, sa.pointee.sa_family == UInt8(AF_INET) {
                var host = [CChar](repeating: 0, count: Int(NI_MAXHOST))
                if getnameinfo(sa, socklen_t(sa.pointee.sa_len), &host, socklen_t(host.count), nil, 0, NI_NUMERICHOST) == 0 {
                    let ip = String(cString: host)
                    if !ip.hasPrefix("169.254.") {
                        return ip
                    }
                }
            }
            ptr = cur.pointee.ifa_next
        }
        return ""
    }
}
#endif
