import AVFAudio
import AVFoundation
import Foundation
import LocalAuthentication
import Network
import SwiftUI
import UIKit

/// Unified authorization state surfaced in Settings ("系统权限中心") and connection banners.
enum QlinkPermissionStatus: String, Equatable {
    case granted
    case notDetermined
    case denied
    case restricted
    case unknown
    case unavailable

    var label: String {
        switch self {
        case .granted: return "已授权"
        case .notDetermined: return "未请求"
        case .denied: return "已拒绝"
        case .restricted: return "受限制"
        case .unknown: return "待检测"
        case .unavailable: return "不可用"
        }
    }

    var badgeTextColor: Color {
        switch self {
        case .granted: return Color(red: 0.08, green: 0.50, blue: 0.24)
        case .denied, .restricted: return Color(red: 0.80, green: 0.20, blue: 0.18)
        case .notDetermined: return Color(red: 0.76, green: 0.44, blue: 0.06)
        case .unknown, .unavailable: return Color(red: 0.43, green: 0.43, blue: 0.45)
        }
    }

    var badgeFillColor: Color {
        switch self {
        case .granted: return Color(red: 0.08, green: 0.56, blue: 0.28).opacity(0.12)
        case .denied, .restricted: return Color(red: 0.85, green: 0.22, blue: 0.20).opacity(0.12)
        case .notDetermined: return Color(red: 0.90, green: 0.52, blue: 0.08).opacity(0.14)
        case .unknown, .unavailable: return Color.black.opacity(0.06)
        }
    }
}

/// Apple TN3179 on-demand Local Network permission probe using Bonjour (`_qlink._udp`).
///
/// Works WITHOUT requiring the restricted `com.apple.developer.networking.multicast` entitlement:
/// - Publishes an ephemeral `_qlink._udp` service via `NWListener` and simultaneously browses
///   `_qlink._udp` via `NWBrowser` (declared in `NSBonjourServices`).
/// - Observing `kDNSServiceErr_PolicyDenied (-65570)` or `NWPath.UnsatisfiedReason.localNetworkDenied`
///   immediately resolves `.denied`.
/// - Discovering the local Bonjour service immediately resolves `.granted`.
/// - Never starts automatically on app cold launch; invoke strictly on demand.
final class IOSLocalNetworkPermissionProbe {
    /// `kDNSServiceErr_PolicyDenied` from `<dns_sd.h>` (TN3179).
    private static let policyDeniedDnsErrorCode: Int32 = -65570
    private static let bonjourServiceType = "_qlink._udp"

    private let queue = DispatchQueue(label: "io.qlink.ios.localnet.probe", qos: .userInitiated)
    private var browser: NWBrowser?
    private var listener: NWListener?
    private var pathMonitor: NWPathMonitor?
    private var timeoutWork: DispatchWorkItem?
    private var activeToken: UInt64 = 0

    deinit {
        let work = timeoutWork
        let b = browser
        let l = listener
        let m = pathMonitor
        timeoutWork = nil
        browser = nil
        listener = nil
        pathMonitor = nil
        queue.async {
            work?.cancel()
            b?.stateUpdateHandler = nil
            b?.browseResultsChangedHandler = nil
            b?.cancel()
            l?.stateUpdateHandler = nil
            l?.newConnectionHandler = nil
            l?.cancel()
            m?.pathUpdateHandler = nil
            m?.cancel()
        }
    }

    func cancel() {
        queue.async { [weak self] in
            self?.teardownLocked()
        }
    }

    func probe(timeoutSeconds: TimeInterval = 5.0, completion: @escaping @MainActor (QlinkPermissionStatus) -> Void) {
        queue.async { [weak self] in
            guard let self else { return }
            self.teardownLocked()
            self.activeToken &+= 1
            let token = self.activeToken
            var finished = false

            let resolve: (QlinkPermissionStatus) -> Void = { [weak self] status in
                guard let self, !finished, self.activeToken == token else { return }
                finished = true
                self.teardownLocked()
                Task { @MainActor in
                    completion(status)
                }
            }

            // 1. Check NWPath unsatisfiedReason for localNetworkDenied (iOS 14.2+).
            let monitor = NWPathMonitor()
            monitor.pathUpdateHandler = { path in
                if path.status == .unsatisfied && path.unsatisfiedReason == .localNetworkDenied {
                    resolve(.denied)
                }
            }
            monitor.start(queue: self.queue)
            self.pathMonitor = monitor

            // 2. Self-publish an ephemeral `_qlink._udp` Bonjour service so `.granted` resolves
            //    immediately even when no remote Qlink PC is online on the current LAN.
            let listenerParams = NWParameters.udp
            listenerParams.includePeerToPeer = true
            if let listener = try? NWListener(using: listenerParams) {
                let uniqueName = "qlink-probe-\(UUID().uuidString.prefix(8))"
                listener.service = NWListener.Service(name: uniqueName, type: Self.bonjourServiceType)
                listener.stateUpdateHandler = { state in
                    switch state {
                    case .waiting(let err), .failed(let err):
                        if Self.isLocalNetworkDenied(err) {
                            resolve(.denied)
                        }
                    default:
                        break
                    }
                }
                listener.newConnectionHandler = { conn in
                    conn.cancel()
                }
                listener.start(queue: self.queue)
                self.listener = listener
            }

            // 3. Browse `_qlink._udp` via NWBrowser (TN3179 canonical check).
            let browserParams = NWParameters()
            browserParams.includePeerToPeer = true
            let browser = NWBrowser(for: .bonjour(type: Self.bonjourServiceType, domain: nil), using: browserParams)
            browser.stateUpdateHandler = { state in
                switch state {
                case .waiting(let err), .failed(let err):
                    if Self.isLocalNetworkDenied(err) {
                        resolve(.denied)
                    }
                default:
                    break
                }
            }
            browser.browseResultsChangedHandler = { results, _ in
                if !results.isEmpty {
                    resolve(.granted)
                }
            }
            browser.start(queue: self.queue)
            self.browser = browser

            // 4. Bounded fallback timeout so offline/airplane-mode devices never hang or falsely show denied.
            let work = DispatchWorkItem {
                resolve(.unknown)
            }
            self.timeoutWork = work
            self.queue.asyncAfter(deadline: .now() + max(1.5, timeoutSeconds), execute: work)
        }
    }

    private func teardownLocked() {
        timeoutWork?.cancel()
        timeoutWork = nil
        browser?.stateUpdateHandler = nil
        browser?.browseResultsChangedHandler = nil
        browser?.cancel()
        browser = nil
        listener?.stateUpdateHandler = nil
        listener?.newConnectionHandler = nil
        listener?.cancel()
        listener = nil
        pathMonitor?.pathUpdateHandler = nil
        pathMonitor?.cancel()
        pathMonitor = nil
    }

    private static func isLocalNetworkDenied(_ error: NWError) -> Bool {
        if case .dns(let code) = error, code == policyDeniedDnsErrorCode {
            return true
        }
        return false
    }
}

/// Centralized iOS system permission monitor for Settings ("系统权限中心") and in-app banners.
@MainActor
final class SystemPermissionsManager: ObservableObject {
    @Published private(set) var localNetworkStatus: QlinkPermissionStatus = .unknown
    @Published private(set) var isProbingLocalNetwork: Bool = false
    @Published private(set) var microphoneStatus: QlinkPermissionStatus = .notDetermined
    @Published private(set) var cameraStatus: QlinkPermissionStatus = .notDetermined
    @Published private(set) var biometricsStatus: QlinkPermissionStatus = .unknown
    @Published private(set) var biometricsTitle: String = "面容 ID"
    @Published private(set) var biometricsIcon: String = "faceid"
    @Published private(set) var biometricsVerifiedOnce: Bool = UserDefaults.standard.bool(forKey: "qlink.ios.biometricsVerifiedOnce")

    let clipboardNote: String = "远控键盘使用原生粘贴按钮（免弹窗）；电脑→手机同步始终可用；如需自动双向同步可在系统设置将「从其他 App 粘贴」设为允许。"

    private let localNetworkProbe = IOSLocalNetworkPermissionProbe()
    private var hasProbedLocalNetwork = false
    private var pendingPostPromptRecheck = false
    private var localNetworkProbeSeq: UInt64 = 0
    nonisolated(unsafe) private var foregroundObserver: NSObjectProtocol?
    nonisolated(unsafe) private var resignActiveObserver: NSObjectProtocol?
    nonisolated(unsafe) private var becomeActiveObserver: NSObjectProtocol?

    init() {
        refreshNonIntrusiveStatuses()

        let nc = NotificationCenter.default
        foregroundObserver = nc.addObserver(
            forName: UIApplication.willEnterForegroundNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            Task { @MainActor [weak self] in
                guard let self else { return }
                self.refreshNonIntrusiveStatuses()
                // Only re-probe Local Network on foreground return if the user already triggered
                // a LAN probe/action earlier (never spam a cold-launch permission alert).
                if self.hasProbedLocalNetwork {
                    self.probeLocalNetwork(force: true)
                }
            }
        }

        resignActiveObserver = nc.addObserver(
            forName: UIApplication.willResignActiveNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            Task { @MainActor [weak self] in
                guard let self else { return }
                if self.isProbingLocalNetwork {
                    self.pendingPostPromptRecheck = true
                }
            }
        }

        becomeActiveObserver = nc.addObserver(
            forName: UIApplication.didBecomeActiveNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            Task { @MainActor [weak self] in
                guard let self else { return }
                self.refreshNonIntrusiveStatuses()
                if self.pendingPostPromptRecheck {
                    self.pendingPostPromptRecheck = false
                    if self.localNetworkStatus != .granted {
                        self.probeLocalNetwork(force: true)
                    }
                }
            }
        }
    }

    deinit {
        localNetworkProbe.cancel()
        let nc = NotificationCenter.default
        if let obs = foregroundObserver { nc.removeObserver(obs) }
        if let obs = resignActiveObserver { nc.removeObserver(obs) }
        if let obs = becomeActiveObserver { nc.removeObserver(obs) }
    }

    var hasAnyDeniedPermission: Bool {
        localNetworkStatus == .denied
            || microphoneStatus == .denied
            || cameraStatus == .denied
            || biometricsStatus == .denied
    }

    /// Refreshes all read-only permission statuses without triggering any system permission prompt.
    func refreshNonIntrusiveStatuses() {
        microphoneStatus = Self.currentMicrophoneStatus()
        cameraStatus = Self.currentCameraStatus()
        let bio = Self.currentBiometricsState()
        biometricsStatus = bio.status
        biometricsTitle = bio.title
        biometricsIcon = bio.icon
    }

    /// On-demand TN3179 Local Network probe. Never called on cold launch.
    func probeLocalNetwork(force: Bool = false) {
        if !force && (isProbingLocalNetwork || localNetworkStatus == .granted) {
            return
        }
        hasProbedLocalNetwork = true
        isProbingLocalNetwork = true
        localNetworkProbeSeq &+= 1
        let seq = localNetworkProbeSeq
        localNetworkProbe.probe { [weak self] status in
            guard let self, self.localNetworkProbeSeq == seq else { return }
            self.isProbingLocalNetwork = false
            self.localNetworkStatus = status
        }
    }

    func probeLocalNetworkIfNeeded() {
        guard !hasProbedLocalNetwork || localNetworkStatus == .denied || localNetworkStatus == .unknown else {
            return
        }
        probeLocalNetwork(force: localNetworkStatus == .denied)
    }

    func requestMicrophonePermission(completion: (@MainActor (Bool) -> Void)? = nil) {
        let current = Self.currentMicrophoneStatus()
        if current == .denied || current == .restricted {
            microphoneStatus = current
            Self.openAppSettings()
            completion?(false)
            return
        }
        if current == .granted {
            microphoneStatus = .granted
            completion?(true)
            return
        }
        if #available(iOS 17.0, *) {
            AVAudioApplication.requestRecordPermission { [weak self] granted in
                Task { @MainActor in
                    self?.refreshNonIntrusiveStatuses()
                    completion?(granted)
                }
            }
        } else {
            AVAudioSession.sharedInstance().requestRecordPermission { [weak self] granted in
                Task { @MainActor in
                    self?.refreshNonIntrusiveStatuses()
                    completion?(granted)
                }
            }
        }
    }

    func requestCameraPermission(completion: (@MainActor (Bool) -> Void)? = nil) {
        let current = Self.currentCameraStatus()
        if current == .denied || current == .restricted {
            cameraStatus = current
            Self.openAppSettings()
            completion?(false)
            return
        }
        if current == .granted {
            cameraStatus = .granted
            completion?(true)
            return
        }
        AVCaptureDevice.requestAccess(for: .video) { [weak self] granted in
            Task { @MainActor in
                self?.refreshNonIntrusiveStatuses()
                completion?(granted)
            }
        }
    }

    func requestBiometricsPermission(completion: (@MainActor (Bool) -> Void)? = nil) {
        let state = Self.currentBiometricsState()
        biometricsStatus = state.status
        biometricsTitle = state.title
        biometricsIcon = state.icon
        if state.status == .denied {
            Self.openAppSettings()
            completion?(false)
            return
        }
        guard state.status == .granted else {
            Self.openAppSettings()
            completion?(false)
            return
        }
        let ctx = LAContext()
        ctx.evaluatePolicy(.deviceOwnerAuthenticationWithBiometrics, localizedReason: "验证身份以确认\(state.title)可用于自动解锁被控电脑") { [weak self] ok, _ in
            Task { @MainActor in
                if ok {
                    UserDefaults.standard.set(true, forKey: "qlink.ios.biometricsVerifiedOnce")
                    self?.biometricsVerifiedOnce = true
                }
                self?.refreshNonIntrusiveStatuses()
                completion?(ok)
            }
        }
    }

    static func openAppSettings() {
        guard let url = URL(string: UIApplication.openSettingsURLString) else { return }
        UIApplication.shared.open(url)
    }

    static func currentMicrophoneStatus() -> QlinkPermissionStatus {
        if #available(iOS 17.0, *) {
            switch AVAudioApplication.shared.recordPermission {
            case .granted: return .granted
            case .denied: return .denied
            case .undetermined: return .notDetermined
            @unknown default: return .unknown
            }
        } else {
            switch AVAudioSession.sharedInstance().recordPermission {
            case .granted: return .granted
            case .denied: return .denied
            case .undetermined: return .notDetermined
            @unknown default: return .unknown
            }
        }
    }

    static func currentCameraStatus() -> QlinkPermissionStatus {
        switch AVCaptureDevice.authorizationStatus(for: .video) {
        case .authorized: return .granted
        case .notDetermined: return .notDetermined
        case .denied: return .denied
        case .restricted: return .restricted
        @unknown default: return .unknown
        }
    }

    static func currentBiometricsState() -> (status: QlinkPermissionStatus, title: String, icon: String) {
        let context = LAContext()
        var error: NSError?
        let canEval = context.canEvaluatePolicy(.deviceOwnerAuthenticationWithBiometrics, error: &error)
        let title: String
        let icon: String
        switch context.biometryType {
        case .faceID:
            title = "面容 ID"
            icon = "faceid"
        case .touchID:
            title = "触控 ID"
            icon = "touchid"
        default:
            title = "面容 ID / 生物识别"
            icon = "faceid"
        }

        if canEval {
            return (.granted, title, icon)
        }
        guard let err = error,
              err.domain == LAError.errorDomain,
              let code = LAError.Code(rawValue: err.code) else {
            return (.unavailable, title, icon)
        }
        switch code {
        case .biometryNotAvailable:
            // When Face ID hardware exists (`biometryType != .none`) and `canEvaluatePolicy`
            // fails with `.biometryNotAvailable`, the user has denied Face ID permission for this app.
            return (context.biometryType == .none ? .unavailable : .denied, title, icon)
        case .biometryNotEnrolled, .passcodeNotSet:
            return (.notDetermined, title, icon)
        case .biometryLockout:
            return (.restricted, title, icon)
        default:
            return (.unavailable, title, icon)
        }
    }
}
