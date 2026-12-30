import AVFoundation
import Foundation
import Network
import QlinkCore
#if os(iOS)
import AVFAudio
import Security
import UIKit
#elseif os(macOS)
import AppKit
#endif
import VideoToolbox

#if os(iOS)
private enum QlinkIdentityKeychain {
    enum LoadResult {
        case found(Data)
        case notFound
        case unavailable(OSStatus)
    }

    private static var service: String {
        "\(Bundle.main.bundleIdentifier ?? "io.qlink.ios").device-identity"
    }
    private static let account = "ed25519-identity-json"

    static func isValidIdentityJson(_ data: Data) -> Bool {
        guard !data.isEmpty,
              let obj = try? JSONSerialization.jsonObject(with: data, options: []),
              let dict = obj as? [String: Any],
              let deviceId = dict["device_id"] as? String,
              !deviceId.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty,
              let secretHex = dict["secret_key_hex"] as? String,
              secretHex.count == 64,
              secretHex.utf8.allSatisfy({
                  ($0 >= 48 && $0 <= 57) || ($0 >= 65 && $0 <= 70) || ($0 >= 97 && $0 <= 102)
              }) else {
            return false
        }
        return true
    }

    static func load() -> LoadResult {
        let query: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: account,
            kSecReturnData as String: true,
            kSecMatchLimit as String: kSecMatchLimitOne
        ]
        var item: CFTypeRef?
        let status = SecItemCopyMatching(query as CFDictionary, &item)
        switch status {
        case errSecSuccess:
            if let data = item as? Data, isValidIdentityJson(data) {
                return .found(data)
            }
            return .notFound
        case errSecItemNotFound:
            return .notFound
        default:
            return .unavailable(status)
        }
    }

    static func save(_ data: Data) {
        guard isValidIdentityJson(data) else { return }
        let baseQuery: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: account
        ]
        let attrsToUpdate: [String: Any] = [
            kSecValueData as String: data,
            kSecAttrAccessible as String: kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
        ]
        let updateStatus = SecItemUpdate(baseQuery as CFDictionary, attrsToUpdate as CFDictionary)
        if updateStatus == errSecItemNotFound {
            var addQuery = baseQuery
            addQuery[kSecValueData as String] = data
            addQuery[kSecAttrAccessible as String] = kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
            _ = SecItemAdd(addQuery as CFDictionary, nil)
        }
        // Never call SecItemDelete on transient errors (e.g. errSecInteractionNotAllowed).
    }
}
#endif

struct RemoteDirEntry: Codable, Identifiable, Equatable {
    let name: String
    let is_dir: Bool
    let size: UInt64
    let modified_unix_s: UInt64
    var id: String { "\(is_dir ? "D" : "F"):\(name)" }
}

struct RemoteDirListing: Codable {
    let path: String
    let entries: [RemoteDirEntry]
}

struct RemoteDirPage: Codable {
    let path: String
    let entries: [RemoteDirEntry]
    let total_count: UInt32
    let next_cursor: UInt32
    let has_more: Bool
    let skipped_count: UInt32
    let error_kind: String
    let error: String?

    init(
        path: String,
        entries: [RemoteDirEntry],
        total_count: UInt32 = 0,
        next_cursor: UInt32 = 0,
        has_more: Bool = false,
        skipped_count: UInt32 = 0,
        error_kind: String = "",
        error: String? = nil
    ) {
        self.path = path
        self.entries = entries
        self.total_count = total_count
        self.next_cursor = next_cursor
        self.has_more = has_more
        self.skipped_count = skipped_count
        self.error_kind = error_kind
        self.error = error
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        path = (try? c.decode(String.self, forKey: .path)) ?? ""
        entries = (try? c.decode([RemoteDirEntry].self, forKey: .entries)) ?? []
        total_count = (try? c.decode(UInt32.self, forKey: .total_count)) ?? UInt32(entries.count)
        next_cursor = (try? c.decode(UInt32.self, forKey: .next_cursor)) ?? 0
        has_more = (try? c.decode(Bool.self, forKey: .has_more)) ?? false
        skipped_count = (try? c.decode(UInt32.self, forKey: .skipped_count)) ?? 0
        error_kind = (try? c.decode(String.self, forKey: .error_kind)) ?? ""
        error = try? c.decodeIfPresent(String.self, forKey: .error)
    }
}

struct RemoteDisplayInfo: Codable, Identifiable, Equatable {
    let index: UInt32
    let device_name: String
    let friendly_name: String
    let width: UInt32
    let height: UInt32
    let refresh_hz: UInt32
    let scale_pct: UInt32
    let is_primary: Bool
    var is_virtual: Bool? = nil
    var native_width: UInt32? = nil
    var native_height: UInt32? = nil
    var supported_modes: [String]? = nil
    var id: UInt32 { index }
}

struct RemoteTelemetry: Equatable {
    var routeName: String = "智能选路中"
    var isRelayOnly: Bool = false
    var fps: Float = 0
    var submittedFps: Float = 0
    var renderedFps: Float? = nil
    var kbps: Float = 0
    var rttMs: Float = 0
    var frameDelayMs: Float = 0
    var capP50Ms: Float = 0
    var encP50Ms: Float = 0
    var netFecP50Ms: Float = 0
    var decP50Ms: Float = 0
    var presentP50Ms: Float = 0
    var lossPct: Float = 0
    var fecUnrecFrames: UInt32 = 0
    var fecRecovered: UInt32 = 0
    var activeWidth: UInt32 = 0
    var activeHeight: UInt32 = 0
    var activeFps: UInt32 = 0
    var bytesRxTotal: UInt64 = 0
    var connectedSecs: UInt64 = 0
    var hostIp: String = "-"
    var clientIp: String = "-"
    var codecName: String = "H264"
    var captureMode: String = "DXGI"
    var encoderName: String = ""

    var displayFps: Float {
        if let r = renderedFps, r > 0 { return r }
        if submittedFps > 0 { return submittedFps }
        return fps
    }

    var segmentedSumMs: Float {
        capP50Ms + encP50Ms + netFecP50Ms + decP50Ms + presentP50Ms
    }

    var displayFrameDelayMs: Float {
        if frameDelayMs > 0.5 { return frameDelayMs }
        return segmentedSumMs
    }
}

struct PortForwardEntry: Identifiable, Equatable {
    let localPort: UInt16
    let remoteHost: String
    let remotePort: UInt16
    let summary: String
    var id: UInt16 { localPort }
}

struct FileTransferProgress: Equatable {
    var direction: String // "download" | "upload"
    var name: String
    var remotePath: String
    var localPath: String
    var doneBytes: UInt64
    var totalBytes: UInt64
    var speedBps: UInt64
    var resumedFrom: UInt64
    var state: String // "running" | "paused" | "done" | "error"
    var error: String? = nil

    var fraction: Double {
        guard totalBytes > 0 else { return 0 }
        return min(1.0, max(0.0, Double(doneBytes) / Double(totalBytes)))
    }
}

struct StunProbeResult: Codable, Equatable {
    let server: String
    let mapped: String
    let rtt_ms: Double
}

struct NetworkDiagReport: Codable, Equatable {
    let nat_type: String
    let is_symmetric_nat: Bool
    let lan_v4: [String]
    let public_v6: [String]
    let physical_gateways: [String]
    let upnp_mapped: String?
    let stun_results: [StunProbeResult]
    let overlay_nics_detected: [String]
    let overlay_policy_enabled: Bool
    let phone_hotspot: String?
    let tun_bypass_if_index: UInt32?
    let p2p_verdict: String
    let recommendations: [String]
}

struct LocalNetworkInterface: Codable, Identifiable, Equatable {
    let name: String
    let mac: String
    let ip: String
    let ips: [String]
    let is_physical: Bool

    var id: String { "\(name):\(mac)" }
}

struct ProxyTestReport: Codable, Equatable {
    let ok: Bool
    let latency_ms: UInt64
    let scheme: String
    let proxy: String
    let target: String
    let detail: String
}

enum QlinkHostClipboardMode {
    static let bidirectional = UInt32(QLINK_CLIPBOARD_BIDIRECTIONAL)
    static let sendOnly = UInt32(QLINK_CLIPBOARD_SEND_ONLY)
    static let receiveOnly = UInt32(QLINK_CLIPBOARD_RECEIVE_ONLY)
    static let disabled = UInt32(QLINK_CLIPBOARD_DISABLED)
}

/// Thread-safe holder for high-frequency media callbacks invoked directly from Rust Tokio threads.
private final class MediaCallbackBox: @unchecked Sendable {
    private let lock = NSLock()
    private var _onVideoFrame: ((_ codec: UInt8, _ keyframe: Bool, _ rtpTs90k: UInt32, _ data: Data) -> Void)?
    private var _onAudioPcm: ((_ sampleRate: UInt32, _ channels: UInt16, _ pcm: [Int16]) -> Void)?
    private var _audioOutputMuted: Bool = false
    private var _lastVideoFrameAt: Date = .distantPast
    private var _rawHandle: OpaquePointer?
    private var _lastNetPathKey: String = ""

    /// Records the latest NWPath fingerprint; returns true only when an existing path actually changed.
    func updateNetPathKey(_ key: String) -> Bool {
        lock.lock()
        defer { lock.unlock() }
        let changed = !_lastNetPathKey.isEmpty && _lastNetPathKey != key
        _lastNetPathKey = key
        return changed
    }

    var onVideoFrame: ((_ codec: UInt8, _ keyframe: Bool, _ rtpTs90k: UInt32, _ data: Data) -> Void)? {
        get { lock.lock(); defer { lock.unlock() }; return _onVideoFrame }
        set { lock.lock(); defer { lock.unlock() }; _onVideoFrame = newValue }
    }

    var onAudioPcm: ((_ sampleRate: UInt32, _ channels: UInt16, _ pcm: [Int16]) -> Void)? {
        get { lock.lock(); defer { lock.unlock() }; return _onAudioPcm }
        set { lock.lock(); defer { lock.unlock() }; _onAudioPcm = newValue }
    }

    var audioOutputMuted: Bool {
        get { lock.lock(); defer { lock.unlock() }; return _audioOutputMuted }
        set { lock.lock(); defer { lock.unlock() }; _audioOutputMuted = newValue }
    }

    var lastVideoFrameAt: Date {
        get { lock.lock(); defer { lock.unlock() }; return _lastVideoFrameAt }
        set { lock.lock(); defer { lock.unlock() }; _lastVideoFrameAt = newValue }
    }

    var rawHandle: OpaquePointer? {
        get { lock.lock(); defer { lock.unlock() }; return _rawHandle }
        set { lock.lock(); defer { lock.unlock() }; _rawHandle = newValue }
    }
}

private final class MicPcmChunker: @unchecked Sendable {
    let chunkSamples: Int
    private var pending: [Int16] = []

    init(chunkFrames: Int = 960, channels: Int = 2) {
        self.chunkSamples = chunkFrames * channels
        self.pending.reserveCapacity(self.chunkSamples * 4)
    }

    func push(ptr: UnsafePointer<Int16>, sampleCount: Int, handle: OpaquePointer) {
        guard sampleCount > 0 else { return }
        if pending.isEmpty && sampleCount == chunkSamples {
            qlink_client_send_mic_pcm(handle, ptr, chunkSamples)
            return
        }
        pending.append(contentsOf: UnsafeBufferPointer(start: ptr, count: sampleCount))
        var offset = 0
        while pending.count - offset >= chunkSamples {
            pending.withUnsafeBufferPointer { buf in
                if let base = buf.baseAddress {
                    qlink_client_send_mic_pcm(handle, base.advanced(by: offset), chunkSamples)
                }
            }
            offset += chunkSamples
        }
        if offset > 0 {
            pending.removeFirst(offset)
        }
        if pending.count > chunkSamples * 8 {
            pending.removeFirst(pending.count - chunkSamples * 2)
        }
    }
}

/// Isolated high-frequency telemetry & file-transfer progress store so 500ms updates
/// redraw only leaf HUD / drawer / progress views instead of the entire SwiftUI root tree.
@MainActor
final class QlinkTelemetryStore: ObservableObject {
    @Published var telemetry = RemoteTelemetry()
    @Published var activeFileTransfer: FileTransferProgress? = nil
}

/// Swift bridge wrapping the Rust `qlink-mobile-ffi` C ABI.
@MainActor
final class QlinkBridge: ObservableObject {
    @Published var isConnected = false
    /// Flips to true as soon as the Rust FFI client and video caps finish initializing.
    @Published private(set) var isCoreReady = false
    // Apple surfaces use a successful submission as their readiness signal.
    @Published private(set) var hasFirstVideoFrame = false
    @Published var statusText = "未连接"
    /// Non-published atomic timestamp updated from Rust video callback thread (ZERO MainActor/SwiftUI overhead!).
    nonisolated var lastVideoFrameAt: Date {
        get { mediaCallbacks.lastVideoFrameAt }
        set { mediaCallbacks.lastVideoFrameAt = newValue }
    }
    let telemetryStore = QlinkTelemetryStore()
    var telemetry: RemoteTelemetry {
        get { telemetryStore.telemetry }
        set { telemetryStore.telemetry = newValue }
    }
    @Published var localDeviceId = ""
    @Published var displays: [RemoteDisplayInfo] = []
    @Published var activeDisplayIndex: UInt32 = 0
    @Published var hostPrivacyMode: UInt32 = 0
    @Published var hostMuted = false
    @Published var hostSessionLocked = false
    @Published var hostRunningAsSystem = true
    @Published var hostAppVersion: String = ""
    @Published var hostOsPlatform: String = ""
    @Published var lastUpdateResult: String = ""
    @Published var captureBlockedReason: String = ""
    @Published var gamepadDriverReady = false

    @Published var ptyOutput = ""
    @Published var ptyConnected = false
    @Published var ptyError: String? = nil
    @Published var portForwards: [PortForwardEntry] = []
    @Published var authChallengeRequired = false
    @Published var authRejectedMessage: String? = nil
    @Published var lastHostStatusMessage: String = ""
    @Published var hostStatusMessageSeq: UInt64 = 0
    @Published var lastAutoUnlockFeedback: (id: UUID, ok: Bool, reason: String)? = nil
    @Published var cursorShapeId: Int = 0
    @Published var remoteCursorVisible: Bool = true
    @Published var lastFrameCursorOmitted: Bool = false
    private var hasVideoFrameCursorOmittedState: Bool = false
    /// Only modern Windows Hosts (v2.3.1+) emit per-frame `cursor_omitted` telemetry;
    /// macOS Hosts and legacy v2.3.0 Windows Hosts do not, so never suppress the local virtual cursor there.
    var supportsCursorOmittedFlag: Bool {
        let plat = hostOsPlatform.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        return (!hostAppVersion.isEmpty && (plat.isEmpty || plat == "windows"))
            || lastFrameCursorOmitted
    }
    var activeFileTransfer: FileTransferProgress? {
        get { telemetryStore.activeFileTransfer }
        set { telemetryStore.activeFileTransfer = newValue }
    }

    /// Persistent single-instance video & audio pipelines bound to the bridge's lifetime
    /// (immune to SwiftUI struct View re-instantiation!).
    let videoController = H264DisplayLayerController()
    let audioEngine = LowLatencyAudioEngine()
    private var micCaptureEngine: AVAudioEngine? = nil
    private var desiredMicEnabled: Bool = false
    private var micToggleGeneration: UInt64 = 0
    var isMicCaptureActive: Bool { desiredMicEnabled || micCaptureEngine != nil }

    private struct PendingConnectRequest {
        let hubUrl: String
        let targetId: String
        let forceRelay: Bool
        let relayAssist: Bool
        let allowPureRelay: Bool
        let allowCfRelay: Bool
    }

    private var handle: OpaquePointer?
    private var pendingAllowPureRelay: Bool? = nil
    private var pendingAllowCfRelay: Bool? = nil
    private var pendingForceTakeover: Bool? = nil
    private var pendingSenderName: String? = nil
    private var pendingAssistCode: String? = nil
    private var pendingConnectRequest: PendingConnectRequest? = nil
    private nonisolated let mediaCallbacks = MediaCallbackBox()
    private var lastTelemetryExAt: Date = .distantPast
    private(set) var lastTelemetryAt: Date = .distantPast
    var lastSubmittedFrameAt: Date? { videoController.lastSubmittedFrameAt }
    var submittedFps: Float { videoController.submittedFps }
    private let ffiControlQueue = DispatchQueue(label: "io.qlink.ios.ffi.lifecycle", qos: .userInitiated)
    private let pathMonitor = NWPathMonitor()
    private let pathMonitorQueue = DispatchQueue(label: "io.qlink.ios.netmon", qos: .utility)

    nonisolated var onVideoFrame: ((_ codec: UInt8, _ keyframe: Bool, _ rtpTs90k: UInt32, _ data: Data) -> Void)? {
        get { mediaCallbacks.onVideoFrame }
        set { mediaCallbacks.onVideoFrame = newValue }
    }
    nonisolated var onAudioPcm: ((_ sampleRate: UInt32, _ channels: UInt16, _ pcm: [Int16]) -> Void)? {
        get { mediaCallbacks.onAudioPcm }
        set { mediaCallbacks.onAudioPcm = newValue }
    }
    nonisolated var audioOutputMuted: Bool {
        get { mediaCallbacks.audioOutputMuted }
        set { mediaCallbacks.audioOutputMuted = newValue }
    }
    var onRemoteClipboard: ((String) -> Void)?
    var onGamepadRumble: ((_ slot: Int, _ largeMotor: Int, _ smallMotor: Int) -> Void)?
    var onMicCaptureStateChanged: ((_ active: Bool, _ errorMessage: String?) -> Void)?
    var onMicPermissionDenied: (() -> Void)?

    init() {
        let cbBox = self.mediaCallbacks
        let video = videoController
        onVideoFrame = { codec, keyframe, ts90k, data in
            video.enqueueAnnexB(data, keyframe: keyframe, rtpTs90k: ts90k, codec: codec)
        }
        let audio = audioEngine
        onAudioPcm = { [weak cbBox] sr, ch, samples in
            guard let cbBox, !cbBox.audioOutputMuted else { return }
            audio.writePcm(sampleRate: sr, channels: ch, samples: samples)
        }
        video.onNeedIdr = { [weak self] in
            Task { @MainActor in self?.requestIdr() }
        }
        video.onRequestCodecFallback = { [weak self] fromCodec, toCodec, reason in
            Task { @MainActor in
                self?.requestCodecFallback(fromCodec: fromCodec, toCodec: toCodec, reason: reason)
            }
        }
        video.onFirstFrameSubmitted = { [weak self] in
            Task { @MainActor in
                guard let self, self.isConnected, self.lastSubmittedFrameAt != nil else { return }
                self.hasFirstVideoFrame = true
            }
        }
        self.audioEngine.isMicActiveProvider = { [weak self] in
            self?.micCaptureEngine != nil
        }
        self.videoController.onDecodeSubmit = { [weak self] decMs, submitMs in
            if let rawH = self?.mediaCallbacks.rawHandle {
                qlink_client_record_decode_present(rawH, decMs, submitMs)
            }
        }
        self.videoController.onLocalFrameDropped = { [weak self] count in
            if let rawH = self?.mediaCallbacks.rawHandle {
                qlink_client_record_local_drop(rawH, count)
            }
        }

        #if os(iOS)
        // Snapshot UIScreen metrics on MainActor (<0.1ms), then move Rust FFI init +
        // identity disk I/O + VideoToolbox hardware probe off the main thread so first frame never stalls.
        let bounds = UIScreen.main.nativeBounds
        let dispLong = min(3840, max(1280, UInt32(max(bounds.width, bounds.height))))
        let dispShort = min(2160, max(720, UInt32(min(bounds.width, bounds.height))))
        let maxFps = UInt32(max(60, min(120, UIScreen.main.maximumFramesPerSecond)))
        let identityDir = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask).first
        ffiControlQueue.async { [weak self] in
            let createdHandle: OpaquePointer?
            var identityURL: URL? = nil
            var preCreateKeychainResult: QlinkIdentityKeychain.LoadResult? = nil
            if let dir = identityDir {
                try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
                let url = dir.appendingPathComponent("qlink-ios-identity.json")
                identityURL = url
                let fileExists = FileManager.default.fileExists(atPath: url.path)
                let existingData = fileExists ? (try? Data(contentsOf: url)) : nil
                let hasValidSandboxFile = existingData.map { QlinkIdentityKeychain.isValidIdentityJson($0) } ?? false
                if !hasValidSandboxFile {
                    let kcRes = QlinkIdentityKeychain.load()
                    preCreateKeychainResult = kcRes
                    switch kcRes {
                    case .found(let restored):
                        try? restored.write(to: url, options: .atomic)
                    case .notFound, .unavailable:
                        if fileExists {
                            try? FileManager.default.removeItem(at: url)
                        }
                    }
                }
                createdHandle = url.path.withCString { qlink_client_create($0) }
            } else {
                createdHandle = qlink_client_create(nil)
            }
            if createdHandle != nil, let url = identityURL {
                let kcRes = preCreateKeychainResult ?? QlinkIdentityKeychain.load()
                if case .notFound = kcRes,
                   let diskData = try? Data(contentsOf: url),
                   QlinkIdentityKeychain.isValidIdentityJson(diskData) {
                    QlinkIdentityKeychain.save(diskData)
                }
            }
            var devId = ""
            if let h = createdHandle {
                var buf = [CChar](repeating: 0, count: 64)
                let len = qlink_client_device_id(h, &buf, buf.count)
                if len > 0 {
                    devId = String(cString: buf)
                }
                // M5: Probe real VideoToolbox HEVC hardware decode + real HW 4K capability off-main-thread.
                let hwHevc = VTIsHardwareDecodeSupported(kCMVideoCodecType_HEVC)
                let codecMask: UInt32 = hwHevc
                    ? (UInt32(QLINK_CODEC_MASK_H264) | UInt32(QLINK_CODEC_MASK_HEVC))
                    : UInt32(QLINK_CODEC_MASK_H264)
                let capW: UInt32 = hwHevc ? 3840 : dispLong
                let capH: UInt32 = hwHevc ? 2160 : dispShort
                qlink_client_set_video_caps(h, codecMask, capW, capH, maxFps)
            }
            let rawBits = createdHandle.map { UInt(bitPattern: $0) } ?? 0
            Task { @MainActor [weak self] in
                guard let self else {
                    if rawBits != 0, let orphan = OpaquePointer(bitPattern: rawBits) {
                        qlink_client_destroy(orphan)
                    }
                    return
                }
                if rawBits != 0, let h = OpaquePointer(bitPattern: rawBits) {
                    DevTelemetry.start()
                    self.handle = h
                    cbBox.rawHandle = h
                    if !devId.isEmpty {
                        self.localDeviceId = devId
                        if self.pendingConnectRequest == nil {
                            self.statusText = "本机就绪"
                        }
                    }
                    qlink_client_set_allow_pure_relay(h, self.pendingAllowPureRelay ?? false)
                    qlink_client_set_allow_cf_relay(h, self.pendingAllowCfRelay ?? false)
                    if let pendingTakeover = self.pendingForceTakeover {
                        qlink_client_set_force_takeover(h, pendingTakeover)
                    }
                    if let pendingName = self.pendingSenderName {
                        self.setSenderName(pendingName)
                    }
                    if let pendingCode = self.pendingAssistCode {
                        self.setAssistCode(pendingCode)
                    }
                    self.registerEventCallback(h)
                    self.reportCurrentThermalState()
                    NotificationCenter.default.addObserver(
                        forName: ProcessInfo.thermalStateDidChangeNotification,
                        object: nil,
                        queue: .main
                    ) { [weak self] _ in
                        Task { @MainActor [weak self] in
                            self?.reportCurrentThermalState()
                        }
                    }
                    // M3: Watch Wi-Fi <-> 5G / route transitions via native NWPathMonitor (<50ms roaming trigger)
                    self.pathMonitor.pathUpdateHandler = { path in
                        let isCellular = path.usesInterfaceType(.cellular) && !path.usesInterfaceType(.wifi) && !path.usesInterfaceType(.wiredEthernet)
                        if let rawH = cbBox.rawHandle {
                            qlink_client_set_cellular_network(rawH, isCellular)
                        }
                        let ifNames = path.availableInterfaces.map { $0.name }.joined(separator: ",")
                        let key = "\(path.status)|\(path.usesInterfaceType(.wifi))|\(path.usesInterfaceType(.cellular))|\(ifNames)"
                        if cbBox.updateNetPathKey(key) {
                            qlink_client_notify_network_changed()
                        }
                    }
                    self.pathMonitor.start(queue: self.pathMonitorQueue)
                    self.isCoreReady = true
                    if let pending = self.pendingConnectRequest {
                        self.pendingConnectRequest = nil
                        self.connect(
                            hubUrl: pending.hubUrl,
                            targetId: pending.targetId,
                            forceRelay: pending.forceRelay,
                            relayAssist: pending.relayAssist,
                            allowPureRelay: pending.allowPureRelay,
                            allowCfRelay: pending.allowCfRelay
                        )
                    }
                } else {
                    self.isCoreReady = true
                    if self.pendingConnectRequest != nil {
                        self.pendingConnectRequest = nil
                        self.statusText = "核心初始化失败，请重试"
                    }
                }
            }
        }
        #else
        DevTelemetry.start()
        let dir = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask).first
        if let dir {
            let appDir = dir.appendingPathComponent("Qlink", isDirectory: true)
            try? FileManager.default.createDirectory(at: appDir, withIntermediateDirectories: true)
            let path = appDir.appendingPathComponent("qlink-macos-identity.json").path
            self.handle = path.withCString { qlink_client_create($0) }
        } else {
            self.handle = qlink_client_create(nil)
        }
        if let h = self.handle {
            cbBox.rawHandle = h
            var buf = [CChar](repeating: 0, count: 64)
            let len = qlink_client_device_id(h, &buf, buf.count)
            if len > 0 {
                self.localDeviceId = String(cString: buf)
                self.statusText = "本机就绪"
            }
            registerEventCallback(h)
            let hwHevc = VTIsHardwareDecodeSupported(kCMVideoCodecType_HEVC)
            let codecMask: UInt32 = hwHevc ? (UInt32(QLINK_CODEC_MASK_H264) | UInt32(QLINK_CODEC_MASK_HEVC)) : UInt32(QLINK_CODEC_MASK_H264)
            let screen = NSScreen.main
            let scale = screen?.backingScaleFactor ?? 2.0
            let size = screen?.frame.size ?? CGSize(width: 1920, height: 1080)
            let dispLong = min(3840, max(1920, UInt32(max(size.width, size.height) * scale)))
            let dispShort = min(2160, max(1080, UInt32(min(size.width, size.height) * scale)))
            let capW: UInt32 = hwHevc ? 3840 : dispLong
            let capH: UInt32 = hwHevc ? 2160 : dispShort
            let maxFps: UInt32 = UInt32(max(60, min(144, screen?.maximumFramesPerSecond ?? 60)))
            qlink_client_set_video_caps(h, codecMask, capW, capH, maxFps)
            reportCurrentThermalState()
            NotificationCenter.default.addObserver(
                forName: ProcessInfo.thermalStateDidChangeNotification,
                object: nil,
                queue: .main
            ) { [weak self] _ in
                Task { @MainActor [weak self] in
                    self?.reportCurrentThermalState()
                }
            }
            pathMonitor.pathUpdateHandler = { path in
                let isCellular = path.usesInterfaceType(.cellular) && !path.usesInterfaceType(.wifi) && !path.usesInterfaceType(.wiredEthernet)
                if let rawH = cbBox.rawHandle {
                    qlink_client_set_cellular_network(rawH, isCellular)
                }
                let ifNames = path.availableInterfaces.map { $0.name }.joined(separator: ",")
                let key = "\(path.status)|\(path.usesInterfaceType(.wifi))|\(path.usesInterfaceType(.cellular))|\(ifNames)"
                if cbBox.updateNetPathKey(key) {
                    qlink_client_notify_network_changed()
                }
            }
            pathMonitor.start(queue: pathMonitorQueue)
        }
        self.isCoreReady = true
        #endif
    }

    private func registerEventCallback(_ h: OpaquePointer) {
        let ud = Unmanaged.passUnretained(self).toOpaque()
        qlink_client_set_event_callback(h, ud) { ud, jsonPtr in
            guard let ud, let jsonPtr else { return }
            let bridge = Unmanaged<QlinkBridge>.fromOpaque(ud).takeUnretainedValue()
            let raw = String(cString: jsonPtr)
            Task { @MainActor in
                bridge.handleEventJson(raw)
            }
        }
    }

    private func handleEventJson(_ raw: String) {
        guard let data = raw.data(using: .utf8),
              let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
              let kind = obj["type"] as? String else { return }

        switch kind {
        case "telemetry_ex":
            let now = Date()
            lastTelemetryExAt = now
            lastTelemetryAt = now
            var t = telemetry
            if let v = obj["rtt_ms"] as? NSNumber { t.rttMs = v.floatValue }
            if let v = obj["frame_delay_ms"] as? NSNumber { t.frameDelayMs = v.floatValue }
            if let v = obj["cap_p50_ms"] as? NSNumber { t.capP50Ms = v.floatValue }
            if let v = obj["enc_p50_ms"] as? NSNumber { t.encP50Ms = v.floatValue }
            if let v = obj["net_fec_p50_ms"] as? NSNumber { t.netFecP50Ms = v.floatValue }
            if let v = obj["dec_p50_ms"] as? NSNumber { t.decP50Ms = v.floatValue }
            if let v = obj["present_p50_ms"] as? NSNumber { t.presentP50Ms = v.floatValue }
            if let v = obj["fps"] as? NSNumber { t.fps = v.floatValue }
            if let v = obj["submitted_fps"] as? NSNumber { t.submittedFps = v.floatValue }
            if let v = obj["rendered_fps"] as? NSNumber {
                t.renderedFps = v.floatValue > 0 ? v.floatValue : nil
            } else if obj["rendered_fps"] is NSNull {
                t.renderedFps = nil
            }
            if let v = obj["kbps"] as? NSNumber { t.kbps = v.floatValue }
            if let v = obj["loss_pct"] as? NSNumber { t.lossPct = v.floatValue }
            if let v = obj["fec_unrec_frames"] as? NSNumber { t.fecUnrecFrames = v.uint32Value }
            if let v = obj["fec_recovered"] as? NSNumber { t.fecRecovered = v.uint32Value }
            if let v = obj["active_width"] as? NSNumber, v.uint32Value >= 320 { t.activeWidth = v.uint32Value }
            if let v = obj["active_height"] as? NSNumber, v.uint32Value >= 240 { t.activeHeight = v.uint32Value }
            if let v = obj["active_fps"] as? NSNumber, v.uint32Value >= 15 { t.activeFps = v.uint32Value }
            if let v = obj["bytes_rx_total"] as? NSNumber { t.bytesRxTotal = v.uint64Value }
            if let v = obj["connected_secs"] as? NSNumber { t.connectedSecs = v.uint64Value }
            if let s = obj["route"] as? String, !s.isEmpty { t.routeName = s }
            if let relayFlag = obj["is_relay_only"] as? Bool {
                t.isRelayOnly = relayFlag
            } else if let rc = obj["route_code"] as? NSNumber {
                t.isRelayOnly = (rc.int32Value == QLINK_ROUTE_RELAY_BACKUP)
            }
            if let s = obj["host_ip"] as? String { t.hostIp = s }
            if let s = obj["client_ip"] as? String { t.clientIp = s }
            if let s = obj["codec"] as? String { t.codecName = s }
            if let s = obj["capture_mode"] as? String { t.captureMode = s }
            if telemetry != t {
                telemetry = t
            }

        case "host_status":
            if let accepted = obj["auth_accepted"] as? Bool, accepted {
                if authChallengeRequired { authChallengeRequired = false }
                if authRejectedMessage != nil { authRejectedMessage = nil }
            }
            if let authMsg = obj["auth_message"] as? String, !authMsg.isEmpty, authMsg != "ok" {
                if authMsg == "sys_service:0" {
                    hostRunningAsSystem = false
                } else if authMsg == "sys_service:1" {
                    hostRunningAsSystem = true
                } else {
                    if authMsg.hasPrefix("unlock_failed:") {
                        let detail = String(authMsg.dropFirst("unlock_failed:".count)).trimmingCharacters(in: .whitespacesAndNewlines)
                        lastAutoUnlockFeedback = (id: UUID(), ok: false, reason: detail)
                    } else if authMsg == "unlock_ok" || authMsg.hasPrefix("unlock_ok:") {
                        let detail = authMsg.hasPrefix("unlock_ok:")
                            ? String(authMsg.dropFirst("unlock_ok:".count)).trimmingCharacters(in: .whitespacesAndNewlines)
                            : ""
                        lastAutoUnlockFeedback = (id: UUID(), ok: true, reason: detail)
                    }
                    lastHostStatusMessage = authMsg
                    hostStatusMessageSeq &+= 1
                }
            }
            if let m = obj["privacy_mode"] as? NSNumber, hostPrivacyMode != m.uint32Value { hostPrivacyMode = m.uint32Value }
            if let m = obj["host_muted"] as? Bool, hostMuted != m { hostMuted = m }
            if let locked = obj["session_locked"] as? Bool, hostSessionLocked != locked {
                hostSessionLocked = locked
            }
            let hasStructuredHostMeta = !((obj["host_app_version"] as? String)?.isEmpty ?? true)
            if let asSys = obj["host_running_as_system"] as? Bool,
               (hasStructuredHostMeta || asSys),
               hostRunningAsSystem != asSys {
                hostRunningAsSystem = asSys
            }
            if let appVer = obj["host_app_version"] as? String, hostAppVersion != appVer {
                hostAppVersion = appVer
            }
            if let osPlat = obj["host_os_platform"] as? String, hostOsPlatform != osPlat {
                hostOsPlatform = osPlat
            }
            if let updRes = obj["last_update_result"] as? String, lastUpdateResult != updRes {
                lastUpdateResult = updRes
            }
            if let blocked = obj["capture_blocked_reason"] as? String, captureBlockedReason != blocked {
                captureBlockedReason = blocked
            }
            if !hasVideoFrameCursorOmittedState,
               let omitted = obj["hw_cursor_omitted_active"] as? Bool,
               lastFrameCursorOmitted != omitted {
                lastFrameCursorOmitted = omitted
            }
            if let g = obj["gamepad_driver_ready"] as? Bool, gamepadDriverReady != g { gamepadDriverReady = g }
            if let d = obj["active_display"] as? NSNumber, activeDisplayIndex != d.uint32Value { activeDisplayIndex = d.uint32Value }
            var nextTel = telemetry
            if let cap = obj["capture_mode"] as? String, !cap.isEmpty { nextTel.captureMode = cap }
            if let cod = obj["codec_name"] as? String, !cod.isEmpty { nextTel.codecName = cod }
            if let enc = obj["encoder_name"] as? String { nextTel.encoderName = enc }
            if let aw = obj["active_width"] as? NSNumber, aw.uint32Value >= 320 { nextTel.activeWidth = aw.uint32Value }
            if let ah = obj["active_height"] as? NSNumber, ah.uint32Value >= 240 { nextTel.activeHeight = ah.uint32Value }
            if let af = obj["active_fps"] as? NSNumber, af.uint32Value >= 15 { nextTel.activeFps = af.uint32Value }
            if telemetry != nextTel {
                telemetry = nextTel
            }
            if let dispArr = obj["displays"],
               let dispData = try? JSONSerialization.data(withJSONObject: dispArr),
               let parsed = try? JSONDecoder().decode([RemoteDisplayInfo].self, from: dispData),
               displays != parsed {
                displays = parsed
            }

        case "auth_challenge":
            authChallengeRequired = true

        case "auth_rejected":
            let msg = (obj["message"] as? String) ?? "验证码校验失败"
            authRejectedMessage = msg
            let nonAssistReject = msg.lowercased().contains("locked")
                || msg.contains("控制中")
                || msg.contains("接管")
                || msg.contains("断开")
                || msg.contains("本机")
                || msg.contains("disabled remote assistance")
            if !nonAssistReject {
                authChallengeRequired = true
            } else {
                authChallengeRequired = false
                statusText = msg
            }

        case "clipboard":
            if let text = obj["text"] as? String, !text.isEmpty {
                onRemoteClipboard?(text)
            }

        case "rumble":
            let slot = (obj["slot"] as? NSNumber)?.intValue ?? 0
            let large = (obj["large_motor"] as? NSNumber)?.intValue ?? 0
            let small = (obj["small_motor"] as? NSNumber)?.intValue ?? 0
            onGamepadRumble?(slot, large, small)

        case "cursor_shape":
            if let sid = (obj["shape_id"] as? NSNumber)?.intValue {
                if cursorShapeId != sid { cursorShapeId = sid }
            }
            if let vis = obj["visible"] as? Bool {
                if remoteCursorVisible != vis { remoteCursorVisible = vis }
            }

        case "cursor_omitted_state":
            hasVideoFrameCursorOmittedState = true
            if let omitted = obj["cursor_omitted"] as? Bool, lastFrameCursorOmitted != omitted {
                lastFrameCursorOmitted = omitted
            }

        case "pty_ready":
            ptyConnected = true
            ptyError = nil

        case "pty_output":
            if let chunk = obj["data"] as? String {
                ptyOutput.append(chunk)
                if ptyOutput.count > 64_000 {
                    ptyOutput = String(ptyOutput.suffix(48_000))
                }
            }

        case "pty_error":
            ptyConnected = false
            if let err = obj["error"] as? String {
                ptyError = err
                ptyOutput.append("\n[错误] \(err)\n")
            }

        case "file_progress":
            let prog = FileTransferProgress(
                direction: (obj["direction"] as? String) ?? "download",
                name: (obj["name"] as? String) ?? "",
                remotePath: (obj["remote_path"] as? String) ?? "",
                localPath: (obj["local_path"] as? String) ?? "",
                doneBytes: (obj["done_bytes"] as? NSNumber)?.uint64Value ?? 0,
                totalBytes: (obj["total_bytes"] as? NSNumber)?.uint64Value ?? 0,
                speedBps: (obj["speed_bps"] as? NSNumber)?.uint64Value ?? 0,
                resumedFrom: (obj["resumed_from"] as? NSNumber)?.uint64Value ?? 0,
                state: (obj["state"] as? String) ?? "running",
                error: obj["error"] as? String
            )
            activeFileTransfer = prog

        case "pty_exit":
            ptyConnected = false
            let code = (obj["code"] as? NSNumber)?.intValue ?? 0
            ptyOutput.append("\n[终端已退出，返回码 \(code)]\n")

        default:
            break
        }
    }

    private static func localizeStatusDetail(_ raw: String) -> String {
        let t = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        if t.isEmpty { return "连接信令服务..." }
        // Pass through Rust Chinese connection stages verbatim without overwriting
        if t.unicodeScalars.contains(where: { $0.value >= 0x4E00 && $0.value <= 0x9FFF }) {
            return t
        }
        let low = t.lowercased()
        if low.contains("connecting") { return "连接信令服务..." }
        if low.contains("timeout") || low.contains("timed out") { return "连接超时，正在重试..." }
        if low.contains("offline") || low.contains("not found") { return "目标设备当前不在线" }
        if low.contains("closed") || low.contains("disconnect") || low.contains("reset") { return "连接已断开" }
        if low.contains("auth") || low.contains("code") { return "等待协助验证码验证..." }
        if low.contains("relay") { return "建立加密通道..." }
        return "正在优化连接路径..."
    }

    func setAllowPureRelay(_ allow: Bool) {
        pendingAllowPureRelay = allow
        if let h = handle {
            qlink_client_set_allow_pure_relay(h, allow)
        }
    }

    func setAllowCfRelay(_ allow: Bool) {
        pendingAllowCfRelay = allow
        if let h = handle {
            qlink_client_set_allow_cf_relay(h, allow)
        }
    }

    func setCellularNetwork(_ isCellular: Bool) {
        if let h = handle {
            qlink_client_set_cellular_network(h, isCellular)
        }
    }

    func setForceTakeover(_ enable: Bool) {
        pendingForceTakeover = enable
        if let h = handle {
            qlink_client_set_force_takeover(h, enable)
        }
    }

    func setSenderName(_ name: String) {
        let trimmed = name.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return }
        pendingSenderName = trimmed
        guard let h = handle else { return }
        trimmed.withCString { qlink_client_set_sender_name(h, $0) }
    }

    func signBindPop(accountId: String) -> (publicKeyHex: String, timestamp: UInt64, signatureHex: String)? {
        guard let h = handle else { return nil }
        let trimmed = accountId.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return nil }
        var buf = [CChar](repeating: 0, count: 1024)
        let rc = trimmed.withCString { cAcc in
            qlink_client_sign_bind_pop(h, cAcc, &buf, buf.count)
        }
        guard rc > 0,
              let data = String(cString: buf).data(using: .utf8),
              let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
              let pk = obj["public_key_hex"] as? String,
              let ts = (obj["bind_timestamp"] as? NSNumber)?.uint64Value,
              let sig = obj["bind_signature_hex"] as? String else {
            return nil
        }
        return (pk, ts, sig)
    }

    func connect(hubUrl: String, targetId: String, forceRelay: Bool, relayAssist: Bool = false, allowPureRelay: Bool = false, allowCfRelay: Bool = false) {
        guard let h = handle else {
            pendingConnectRequest = PendingConnectRequest(
                hubUrl: hubUrl,
                targetId: targetId,
                forceRelay: forceRelay,
                relayAssist: relayAssist,
                allowPureRelay: allowPureRelay,
                allowCfRelay: allowCfRelay
            )
            pendingAllowPureRelay = allowPureRelay
            pendingAllowCfRelay = allowCfRelay
            isConnected = false
            hasFirstVideoFrame = false
            statusText = "正在初始化连接..."
            return
        }
        pendingConnectRequest = nil
        DevTelemetry.log(
            level: "INFO",
            domain: "ffi.session",
            action: "connect",
            outcome: "ok",
            phase: "CONNECTING",
            data: ["target": targetId, "force_relay": forceRelay, "relay_assist": relayAssist]
        )
        let curPath = pathMonitor.currentPath
        let isCellular = curPath.usesInterfaceType(.cellular) && !curPath.usesInterfaceType(.wifi) && !curPath.usesInterfaceType(.wiredEthernet)
        setCellularNetwork(isCellular)
        qlink_client_set_allow_pure_relay(h, allowPureRelay)
        qlink_client_set_allow_cf_relay(h, allowCfRelay)
        setMicCaptureEnabled(false, deactivateOnStop: false)
        isConnected = false
        hasFirstVideoFrame = false
        hostSessionLocked = false
        hostRunningAsSystem = true
        hostAppVersion = ""
        hostOsPlatform = ""
        lastUpdateResult = ""
        captureBlockedReason = ""
        lastFrameCursorOmitted = false
        hasVideoFrameCursorOmittedState = false
        lastAutoUnlockFeedback = nil
        lastVideoFrameAt = .distantPast
        lastTelemetryExAt = .distantPast
        lastTelemetryAt = .distantPast
        telemetry = RemoteTelemetry(routeName: "智能选路")
        statusText = "连接信令服务..."
        audioEngine.resetForNewSession()
        videoController.resetForNewSession()
        let ud = Unmanaged.passUnretained(self).toOpaque()
        let cbs = QlinkCallbacks(
            user_data: ud,
            on_state: { ud, code, routePtr, detailPtr in
                guard let ud else { return }
                let bridge = Unmanaged<QlinkBridge>.fromOpaque(ud).takeUnretainedValue()
                let route = routePtr.map { String(cString: $0) } ?? ""
                let detail = detailPtr.map { String(cString: $0) } ?? ""
                if code == QLINK_STATE_CONNECTING || code == QLINK_STATE_DISCONNECTED || code == QLINK_STATE_ERROR {
                    bridge.audioEngine.resetForNewSession()
                    if code == QLINK_STATE_CONNECTING {
                        bridge.lastVideoFrameAt = .distantPast
                        bridge.videoController.resetForNewSession()
                    }
                }
                Task { @MainActor in
                    switch code {
                    case QLINK_STATE_CONNECTING:
                        bridge.isConnected = false
                        bridge.hasFirstVideoFrame = false
                        bridge.hostSessionLocked = false
                        bridge.hostAppVersion = ""
                        bridge.hostOsPlatform = ""
                        bridge.lastUpdateResult = ""
                        bridge.captureBlockedReason = ""
                        bridge.lastFrameCursorOmitted = false
                        bridge.hasVideoFrameCursorOmittedState = false
                        bridge.lastAutoUnlockFeedback = nil
                        bridge.setMicCaptureEnabled(false, deactivateOnStop: true, notifyIfActive: true)
                        bridge.statusText = QlinkBridge.localizeStatusDetail(detail)
                    case QLINK_STATE_CONNECTED:
                        bridge.isConnected = true
                        bridge.hasFirstVideoFrame = bridge.lastSubmittedFrameAt != nil
                        var t = bridge.telemetry
                        if !route.isEmpty { t.routeName = route }
                        t.isRelayOnly = route.contains("纯中转") || route.localizedCaseInsensitiveContains("relay")
                        bridge.telemetry = t
                        bridge.statusText = "同步桌面画面..."
                        bridge.requestIdr()
                    case QLINK_STATE_ERROR:
                        bridge.isConnected = false
                        bridge.hasFirstVideoFrame = false
                        bridge.hostSessionLocked = false
                        bridge.hostAppVersion = ""
                        bridge.hostOsPlatform = ""
                        bridge.lastUpdateResult = ""
                        bridge.captureBlockedReason = ""
                        bridge.lastFrameCursorOmitted = false
                        bridge.hasVideoFrameCursorOmittedState = false
                        bridge.lastAutoUnlockFeedback = nil
                        bridge.setMicCaptureEnabled(false, deactivateOnStop: true, notifyIfActive: true)
                        bridge.statusText = QlinkBridge.localizeStatusDetail(detail)
                    case QLINK_STATE_DISCONNECTED:
                        bridge.isConnected = false
                        bridge.hasFirstVideoFrame = false
                        bridge.hostSessionLocked = false
                        bridge.hostAppVersion = ""
                        bridge.hostOsPlatform = ""
                        bridge.lastUpdateResult = ""
                        bridge.captureBlockedReason = ""
                        bridge.lastFrameCursorOmitted = false
                        bridge.hasVideoFrameCursorOmittedState = false
                        bridge.lastAutoUnlockFeedback = nil
                        bridge.setMicCaptureEnabled(false, deactivateOnStop: true, notifyIfActive: true)
                        let localized = QlinkBridge.localizeStatusDetail(detail)
                        if detail.contains("接管") || detail.contains("主动断开") {
                            bridge.authRejectedMessage = localized
                            bridge.statusText = localized
                        } else {
                            bridge.statusText = "连接已断开"
                        }
                    default:
                        bridge.statusText = QlinkBridge.localizeStatusDetail(detail)
                    }
                }
            },
            on_video_frame: { ud, codec, keyframe, _fid, ts90k, ptr, len in
                guard let ud, let ptr, len > 0 else { return }
                let bridge = Unmanaged<QlinkBridge>.fromOpaque(ud).takeUnretainedValue()
                let data = Data(bytes: ptr, count: len)
                bridge.mediaCallbacks.lastVideoFrameAt = Date()
                bridge.mediaCallbacks.onVideoFrame?(codec, keyframe, ts90k, data)
            },
            on_audio_pcm: { ud, sr, ch, ptr, count in
                guard let ud, let ptr, count > 0 else { return }
                let bridge = Unmanaged<QlinkBridge>.fromOpaque(ud).takeUnretainedValue()
                let samples = Array(UnsafeBufferPointer(start: ptr, count: count))
                bridge.mediaCallbacks.onAudioPcm?(sr, ch, samples)
            },
            on_telemetry: { ud, rtt, fps, kbps, fec, routeCode in
                guard let ud else { return }
                let bridge = Unmanaged<QlinkBridge>.fromOpaque(ud).takeUnretainedValue()
                let r: String
                let isRelay = (routeCode == QLINK_ROUTE_RELAY_BACKUP)
                switch routeCode {
                case QLINK_ROUTE_LAN_DIRECT: r = "LAN 直连"
                case QLINK_ROUTE_IPV6_DIRECT: r = "IPv6 直连"
                case QLINK_ROUTE_IPV4_P2P: r = "IPv4 P2P"
                default: r = "纯中转 (Relay)"
                }
                Task { @MainActor in
                    bridge.lastTelemetryAt = Date()
                    // Coalesce into a single struct assignment (and yield to telemetry_ex when fresh)
                    // so SwiftUI never re-renders 6x per 500ms tick!
                    guard Date().timeIntervalSince(bridge.lastTelemetryExAt) > 1.2 else { return }
                    var t = bridge.telemetry
                    t.routeName = r
                    t.isRelayOnly = isRelay
                    t.fps = fps
                    t.kbps = kbps
                    t.rttMs = rtt
                    t.fecRecovered = fec
                    if bridge.telemetry != t {
                        bridge.telemetry = t
                    }
                }
            }
        )
        ffiControlQueue.async { [weak self] in
            guard let self else { return }
            let evtUd = Unmanaged.passUnretained(self).toOpaque()
            qlink_client_set_event_callback(h, evtUd) { ud, jsonPtr in
                guard let ud, let jsonPtr else { return }
                let bridge = Unmanaged<QlinkBridge>.fromOpaque(ud).takeUnretainedValue()
                let raw = String(cString: jsonPtr)
                Task { @MainActor in
                    bridge.handleEventJson(raw)
                }
            }
            hubUrl.withCString { cHub in
                targetId.withCString { cTarget in
                    // Pass nil for stun_addr_opt so Rust auto-derives Hub's self-hosted dual-port STUN
                    // (host:3478 + :3480) for Symmetric NAT stride prediction + public STUN fallback.
                    _ = qlink_client_connect_ex(h, cHub, cTarget, nil, forceRelay, relayAssist, cbs)
                }
            }
        }
    }

    func setAssistCode(_ code: String) {
        let trimmed = code.trimmingCharacters(in: .whitespacesAndNewlines)
        pendingAssistCode = trimmed
        guard let h = handle else { return }
        if trimmed.isEmpty {
            qlink_client_set_assist_code(h, nil)
        } else {
            trimmed.withCString { qlink_client_set_assist_code(h, $0) }
        }
    }

    func submitAssistCode(_ code: String) {
        guard let h = handle else { return }
        let trimmed = code.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return }
        authRejectedMessage = nil
        authChallengeRequired = false
        trimmed.withCString { _ = qlink_client_submit_assist_code(h, $0) }
    }

    func setMicCaptureEnabled(_ enabled: Bool, deactivateOnStop: Bool = false, notifyIfActive: Bool = false) {
        let wasActive = desiredMicEnabled || (micCaptureEngine != nil)
        desiredMicEnabled = enabled
        micToggleGeneration &+= 1
        let currentGen = micToggleGeneration

        if !enabled {
            let hadEngine = micCaptureEngine != nil
            if let eng = micCaptureEngine {
                eng.inputNode.removeTap(onBus: 0)
                eng.stop()
                micCaptureEngine = nil
            }
            #if os(iOS)
            if deactivateOnStop {
                audioEngine.deactivateAudioSessionAfterMicStop()
            } else if hadEngine {
                audioEngine.restorePlaybackCategoryIfNeeded(reactivate: isConnected)
            }
            #else
            if hadEngine && !deactivateOnStop {
                audioEngine.restorePlaybackCategoryIfNeeded(reactivate: isConnected)
            }
            #endif
            if notifyIfActive && wasActive {
                onMicCaptureStateChanged?(false, nil)
            }
            return
        }
        guard isConnected else {
            desiredMicEnabled = false
            onMicCaptureStateChanged?(false, "当前未连接到远端，无法开启麦克风")
            return
        }
        guard micCaptureEngine == nil else { return }
        #if os(iOS)
        let handlePermissionResult: @MainActor (Bool) -> Void = { [weak self] granted in
            guard let self else { return }
            // Generation + desiredMicEnabled guard prevents async permission callbacks from
            // turning the microphone back ON after the user disabled it or disconnected.
            guard self.micToggleGeneration == currentGen, self.desiredMicEnabled else {
                return
            }
            guard self.isConnected else {
                self.desiredMicEnabled = false
                self.onMicCaptureStateChanged?(false, "当前未连接到远端，无法开启麦克风")
                return
            }
            guard granted else {
                self.desiredMicEnabled = false
                self.audioEngine.restorePlaybackCategoryIfNeeded(reactivate: self.isConnected)
                self.onMicPermissionDenied?()
                self.onMicCaptureStateChanged?(false, "未授予麦克风权限，请在系统设置中开启")
                return
            }
            self.startMicEngineInternal(generation: currentGen)
        }

        if #available(iOS 17.0, *) {
            switch AVAudioApplication.shared.recordPermission {
            case .granted:
                handlePermissionResult(true)
            case .denied:
                handlePermissionResult(false)
            case .undetermined:
                AVAudioApplication.requestRecordPermission { granted in
                    Task { @MainActor in handlePermissionResult(granted) }
                }
            @unknown default:
                handlePermissionResult(false)
            }
        } else {
            let session = AVAudioSession.sharedInstance()
            switch session.recordPermission {
            case .granted:
                handlePermissionResult(true)
            case .denied:
                handlePermissionResult(false)
            case .undetermined:
                session.requestRecordPermission { granted in
                    Task { @MainActor in handlePermissionResult(granted) }
                }
            @unknown default:
                handlePermissionResult(false)
            }
        }
        #else
        AVCaptureDevice.requestAccess(for: .audio) { [weak self] granted in
            Task { @MainActor in
                guard let self else { return }
                guard self.micToggleGeneration == currentGen, self.desiredMicEnabled else {
                    return
                }
                guard self.isConnected else {
                    self.desiredMicEnabled = false
                    self.onMicCaptureStateChanged?(false, "当前未连接到远端，无法开启麦克风")
                    return
                }
                guard granted else {
                    self.desiredMicEnabled = false
                    self.onMicPermissionDenied?()
                    self.onMicCaptureStateChanged?(false, "未授予麦克风权限，请在系统设置中开启")
                    return
                }
                self.startMicEngineInternal(generation: currentGen)
            }
        }
        #endif
    }

    private func startMicEngineInternal(generation: UInt64) {
        guard micToggleGeneration == generation, desiredMicEnabled, micCaptureEngine == nil else {
            return
        }
        guard isConnected else {
            desiredMicEnabled = false
            onMicCaptureStateChanged?(false, "当前未连接到远端，无法开启麦克风")
            return
        }
        #if os(iOS)
        let session = AVAudioSession.sharedInstance()
        do {
            try session.setCategory(.playAndRecord, mode: .voiceChat, options: [.defaultToSpeaker, .allowBluetooth, .mixWithOthers])
            try session.setActive(true)
        } catch {
            desiredMicEnabled = false
            audioEngine.restorePlaybackCategoryIfNeeded(reactivate: isConnected)
            onMicCaptureStateChanged?(false, "麦克风音频会话初始化失败")
            return
        }
        #endif
        let engine = AVAudioEngine()
        let input = engine.inputNode
        let hwFormat = input.inputFormat(forBus: 0)
        guard hwFormat.sampleRate > 0 else {
            desiredMicEnabled = false
            audioEngine.restorePlaybackCategoryIfNeeded(reactivate: isConnected)
            onMicCaptureStateChanged?(false, "麦克风初始化失败")
            return
        }
        guard let dstFormat = AVAudioFormat(commonFormat: .pcmFormatInt16, sampleRate: 48_000, channels: 2, interleaved: true),
              let converter = AVAudioConverter(from: hwFormat, to: dstFormat) else {
            desiredMicEnabled = false
            audioEngine.restorePlaybackCategoryIfNeeded(reactivate: isConnected)
            onMicCaptureStateChanged?(false, "麦克风音频格式不支持")
            return
        }

        // Install audio tap via a nonisolated helper so Swift 6 never binds @MainActor isolation
        // onto CoreAudio's real-time audio render callback thread.
        let chunker = MicPcmChunker(chunkFrames: 960, channels: 2)
        Self.installMicTap(
            input: input,
            hwFormat: hwFormat,
            dstFormat: dstFormat,
            converter: converter,
            chunker: chunker,
            mediaCallbacks: mediaCallbacks
        )
        do {
            try engine.start()
            micCaptureEngine = engine
            onMicCaptureStateChanged?(true, nil)
        } catch {
            input.removeTap(onBus: 0)
            engine.stop()
            desiredMicEnabled = false
            audioEngine.restorePlaybackCategoryIfNeeded(reactivate: isConnected)
            onMicCaptureStateChanged?(false, "麦克风启动失败")
        }
    }

    nonisolated private static func installMicTap(
        input: AVAudioInputNode,
        hwFormat: AVAudioFormat,
        dstFormat: AVAudioFormat,
        converter: AVAudioConverter,
        chunker: MicPcmChunker,
        mediaCallbacks: MediaCallbackBox
    ) {
        input.installTap(onBus: 0, bufferSize: 960, format: hwFormat) { buffer, _ in
            let outFrames = AVAudioFrameCount(Double(buffer.frameLength) * (48_000.0 / hwFormat.sampleRate) + 32)
            guard let outBuf = AVAudioPCMBuffer(pcmFormat: dstFormat, frameCapacity: max(960, outFrames)) else { return }
            var provided = false
            var convErr: NSError?
            converter.convert(to: outBuf, error: &convErr) { _, outStatus in
                if provided {
                    outStatus.pointee = .noDataNow
                    return nil
                }
                provided = true
                outStatus.pointee = .haveData
                return buffer
            }
            let frames = Int(outBuf.frameLength)
            guard frames > 0, let ptr = outBuf.int16ChannelData?[0], let h = mediaCallbacks.rawHandle else { return }
            chunker.push(ptr: ptr, sampleCount: frames * 2, handle: h)
        }
    }

    func sendMouseAbs(x: Float, y: Float) { if let h = handle { qlink_client_send_mouse_abs(h, x, y) } }
    func sendPenSample(x: Float, y: Float) { if let h = handle { qlink_client_send_pen_sample(h, x, y) } }
    func sendMouseRel(dx: Int32, dy: Int32) { if let h = handle { qlink_client_send_mouse_rel(h, dx, dy) } }
    func sendMouseButton(_ btn: UInt32, pressed: Bool) { if let h = handle { qlink_client_send_mouse_button(h, btn, pressed) } }
    func sendMouseButtonAt(x: Float, y: Float, button: UInt32, pressed: Bool) {
        if let h = handle { qlink_client_send_mouse_button_at(h, x, y, button, pressed) }
    }
    func sendMouseWheel(dx: Int32, dy: Int32) { if let h = handle { qlink_client_send_mouse_wheel(h, dx, dy) } }
    func sendTouchFrame(pointerIds: [UInt32], phases: [UInt8], xs: [Float], ys: [Float]) {
        guard let h = handle else { return }
        let count = min(5, min(pointerIds.count, min(phases.count, min(xs.count, ys.count))))
        guard count > 0 else { return }
        pointerIds.withUnsafeBufferPointer { idsBuf in
            phases.withUnsafeBufferPointer { phasesBuf in
                xs.withUnsafeBufferPointer { xsBuf in
                    ys.withUnsafeBufferPointer { ysBuf in
                        guard let idsPtr = idsBuf.baseAddress,
                              let phasesPtr = phasesBuf.baseAddress,
                              let xsPtr = xsBuf.baseAddress,
                              let ysPtr = ysBuf.baseAddress else { return }
                        qlink_client_send_touch_frame(h, count, idsPtr, phasesPtr, xsPtr, ysPtr)
                    }
                }
            }
        }
    }
    func setVideoPaused(_ paused: Bool) {
        if let h = handle { qlink_client_set_video_paused(h, paused) }
    }
    func sendKey(vk: UInt32, scan: UInt32 = 0, pressed: Bool) {
        if let h = handle { qlink_client_send_key(h, vk, scan, pressed) }
    }
    func sendChord(modVk: UInt32, keyVk: UInt32) {
        sendKey(vk: modVk, pressed: true)
        sendKey(vk: keyVk, pressed: true)
        sendKey(vk: keyVk, pressed: false)
        sendKey(vk: modVk, pressed: false)
    }
    func sendMultiChord(_ vks: [UInt32]) {
        for vk in vks { sendKey(vk: vk, pressed: true) }
        for vk in vks.reversed() { sendKey(vk: vk, pressed: false) }
    }
    @discardableResult
    func sendText(_ text: String) -> Int32 {
        guard let h = handle, isConnected, !text.utf8.contains(0) else { return 0 }
        return text.withCString { qlink_client_try_send_text(h, $0) }
    }
    func sendGamepad(
        slot: UInt32,
        buttons: UInt32,
        leftTrigger: UInt32,
        rightTrigger: UInt32,
        leftX: Int32,
        leftY: Int32,
        rightX: Int32,
        rightY: Int32
    ) {
        guard let h = handle else { return }
        qlink_client_send_gamepad(h, slot, buttons, leftTrigger, rightTrigger, leftX, leftY, rightX, rightY)
    }
    func sendClipboard(_ text: String) {
        guard let h = handle else { return }
        text.withCString { qlink_client_send_clipboard(h, $0) }
    }
    func sendMicPcm(_ pcm: [Int16]) {
        guard let h = handle, !pcm.isEmpty else { return }
        pcm.withUnsafeBufferPointer { buf in
            if let ptr = buf.baseAddress {
                qlink_client_send_mic_pcm(h, ptr, buf.count)
            }
        }
    }
    func requestIdr() { if let h = handle { qlink_client_request_idr(h) } }

    func setQualityIntent(mode: Int32, manualBitrateKbps: UInt32 = 0, maxFps: UInt32 = 60, manualScalePct: UInt32 = 100, allow444: Bool = false) {
        guard let h = handle else { return }
        qlink_client_set_quality_intent(h, mode, manualBitrateKbps, maxFps, manualScalePct, allow444)
    }

    func requestCodecFallback(fromCodec: UInt8, toCodec: UInt8, reason: String) {
        guard let h = handle else { return }
        reason.withCString { qlink_client_request_codec_fallback(h, fromCodec, toCodec, $0) }
    }

    #if QLINK_DEV_CHANNEL
    func startAutoTest() -> Int32 {
        guard let h = handle else { return -1 }
        return qlink_client_start_auto_test(h)
    }

    func stopAutoTest() {
        guard let h = handle else { return }
        qlink_client_stop_auto_test(h)
    }

    nonisolated func autoTestStatusJson() -> String {
        guard let h = mediaCallbacks.rawHandle else { return "{}" }
        var buf = [CChar](repeating: 0, count: 64 * 1024)
        let n = qlink_client_auto_test_status(h, &buf, buf.count)
        guard n > 0 else { return "{}" }
        return String(cString: buf)
    }
    #endif

    func reportCurrentThermalState() {
        guard let h = handle else { return }
        let level: UInt32 = switch ProcessInfo.processInfo.thermalState {
        case .nominal: 0
        case .fair: 1
        case .serious: 2
        case .critical: 3
        @unknown default: 0
        }
        qlink_client_report_thermal_state(h, level)
    }

    func sendHostCommand(action: Int32, enabled: Bool, arg: String = "") {
        guard let h = handle else { return }
        DevTelemetry.log(level: "INFO", domain: "ffi.host_cmd", action: "cmd_\(action)", outcome: "ok", phase: "CONNECTED", data: ["enabled": enabled, "arg_len": arg.count])
        arg.withCString { qlink_client_send_host_command(h, action, enabled, $0) }
    }

    func toggleWindowFullscreen(atX x: Float, y: Float) {
        let useLiveCursor = x < 0 && y < 0
        let cx: Float = useLiveCursor ? -1.0 : min(1, max(0, x))
        let cy: Float = useLiveCursor ? -1.0 : min(1, max(0, y))
        sendHostCommand(
            action: 0,
            enabled: true,
            arg: String(format: "window:toggle_fullscreen:%.4f,%.4f", locale: Locale(identifier: "en_US_POSIX"), cx, cy)
        )
    }

    func sendAnnotationStroke(strokeId: UInt64, colorArgb: UInt32 = 0xFFFF_3B5C, thickness: Float = 4.0, pointsXy: [Float]) {
        guard let h = handle, pointsXy.count >= 2 else { return }
        pointsXy.withUnsafeBufferPointer { buf in
            if let ptr = buf.baseAddress {
                qlink_client_send_annotation_stroke(h, strokeId, colorArgb, thickness, ptr, pointsXy.count / 2)
            }
        }
    }

    func clearAnnotations() {
        guard let h = handle else { return }
        qlink_client_clear_annotations(h)
    }

    /// Tells the Windows Host whether to burn the native Windows cursor into video frames.
    /// Virtual mouse mode sets `false` (only local Windows-styled virtual cursor is shown);
    /// Watch-only & direct-touch modes set `true` (native Windows cursor shown).
    func setHostCursorVisible(_ visible: Bool) {
        sendHostCommand(action: 14, enabled: visible)
    }

    func setRelayAssistHotToggle(_ enabled: Bool) {
        sendHostCommand(action: 0, enabled: enabled, arg: enabled ? "assist:on" : "assist:off")
    }

    #if os(macOS)
    nonisolated static let defaultPtySessionId = "mac-main"
    #else
    nonisolated static let defaultPtySessionId = "ios-main"
    #endif

    func openPty(hubUrl: String, targetId: String, sessionId: String = QlinkBridge.defaultPtySessionId, cols: UInt16 = 80, rows: UInt16 = 24, forceRelay: Bool = false) async -> Bool {
        guard let h = handle else {
            ptyError = "通信引擎未就绪"
            return false
        }
        // Always ensure Rust event callback is active before opening standalone PTY
        // (e.g. from Device Detail before/after a remote desktop session).
        registerEventCallback(h)
        ptyConnected = false
        ptyError = nil
        ptyOutput = ""
        let rc: Int32 = await withCheckedContinuation { cont in
            DispatchQueue.global(qos: .userInitiated).async {
                let code: Int32 = hubUrl.withCString { cHub in
                    targetId.withCString { cTarget in
                        sessionId.withCString { cSid in
                            qlink_client_pty_open(h, cHub, cTarget, cSid, cols, rows, forceRelay)
                        }
                    }
                }
                cont.resume(returning: code)
            }
        }
        if rc != 0 && ptyError == nil {
            ptyError = "连接远程终端失败 (code=\(rc))"
        }
        return rc == 0
    }

    func writePty(_ data: String) {
        guard let h = handle else { return }
        data.withCString { _ = qlink_client_pty_write(h, $0) }
    }

    func resizePty(cols: UInt16, rows: UInt16) {
        guard let h = handle else { return }
        _ = qlink_client_pty_resize(h, cols, rows)
    }

    func closePty() {
        guard let h = handle else { return }
        qlink_client_pty_close(h)
        ptyConnected = false
        ptyError = nil
    }

    func startPortForward(hubUrl: String, targetId: String, localPort: UInt16, remoteHost: String, remotePort: UInt16, forceRelay: Bool = false) async throws -> PortForwardEntry {
        guard let h = handle else { throw NSError(domain: "Qlink", code: -1, userInfo: [NSLocalizedDescriptionKey: "通信引擎未就绪"]) }
        let entry: PortForwardEntry = try await withCheckedThrowingContinuation { cont in
            DispatchQueue.global(qos: .userInitiated).async {
                var buf = [CChar](repeating: 0, count: 512)
                let rc: Int32 = hubUrl.withCString { cHub in
                    targetId.withCString { cTarget in
                        remoteHost.withCString { cRHost in
                            qlink_client_port_forward_start(h, cHub, cTarget, localPort, cRHost, remotePort, forceRelay, &buf, buf.count)
                        }
                    }
                }
                let text = String(cString: buf)
                if rc > 0 {
                    cont.resume(returning: PortForwardEntry(localPort: UInt16(rc), remoteHost: remoteHost, remotePort: remotePort, summary: text))
                } else {
                    cont.resume(throwing: NSError(domain: "Qlink", code: Int(rc), userInfo: [NSLocalizedDescriptionKey: text.isEmpty ? "端口映射启动失败" : text]))
                }
            }
        }
        if !portForwards.contains(where: { $0.localPort == entry.localPort }) {
            portForwards.append(entry)
        }
        return entry
    }

    func stopPortForward(localPort: UInt16) {
        if let h = handle {
            _ = qlink_client_port_forward_stop(h, localPort)
        }
        portForwards.removeAll { $0.localPort == localPort }
    }

    func listRemoteDirPage(
        hubUrl: String,
        targetId: String,
        remotePath: String,
        cursor: UInt32 = 0,
        limit: UInt32 = 500,
        query: String = "",
        forceRelay: Bool = false
    ) async throws -> RemoteDirPage {
        guard let h = handle else {
            throw NSError(domain: "Qlink", code: -1, userInfo: [NSLocalizedDescriptionKey: "通信引擎未就绪"])
        }
        return try await withCheckedThrowingContinuation { cont in
            DispatchQueue.global(qos: .userInitiated).async {
                let ptr: UnsafeMutablePointer<CChar>? = hubUrl.withCString { cHub in
                    targetId.withCString { cTarget in
                        remotePath.withCString { cPath in
                            query.withCString { cQuery in
                                qlink_client_list_dir_page(h, cHub, cTarget, cPath, cursor, limit, cQuery, forceRelay)
                            }
                        }
                    }
                }
                guard let ptr else {
                    cont.resume(throwing: NSError(domain: "Qlink", code: -2, userInfo: [NSLocalizedDescriptionKey: "目录读取失败（内存不足）"]))
                    return
                }
                defer { qlink_string_free(ptr) }
                let text = String(cString: ptr)
                guard let data = text.data(using: .utf8),
                      let parsed = try? JSONDecoder().decode(RemoteDirPage.self, from: data) else {
                    cont.resume(throwing: NSError(domain: "Qlink", code: -5, userInfo: [NSLocalizedDescriptionKey: "目录数据解析失败"]))
                    return
                }
                cont.resume(returning: parsed)
            }
        }
    }

    func listRemoteDir(
        hubUrl: String,
        targetId: String,
        remotePath: String,
        forceRelay: Bool = false
    ) async throws -> RemoteDirListing {
        let page = try await listRemoteDirPage(
            hubUrl: hubUrl,
            targetId: targetId,
            remotePath: remotePath,
            cursor: 0,
            limit: 2000,
            query: "",
            forceRelay: forceRelay
        )
        if let err = page.error, !err.isEmpty, page.entries.isEmpty {
            throw NSError(domain: "Qlink", code: -1, userInfo: [NSLocalizedDescriptionKey: err])
        }
        return RemoteDirListing(path: page.path, entries: page.entries)
    }

    @discardableResult
    func enableFileHost(hubUrl: String, fileRoot: String, stunAddr: String? = nil) -> Bool {
        guard let h = handle else { return false }
        let rc: Int32 = hubUrl.withCString { cHub in
            fileRoot.withCString { cRoot in
                if let stun = stunAddr, !stun.isEmpty {
                    return stun.withCString { cStun in
                        qlink_client_enable_file_host(h, cHub, cRoot, cStun)
                    }
                } else {
                    return qlink_client_enable_file_host(h, cHub, cRoot, nil)
                }
            }
        }
        return rc == 0
    }

    func disableFileHost() {
        guard let h = handle else { return }
        qlink_client_disable_file_host(h)
    }

    func downloadRemoteFile(
        hubUrl: String,
        targetId: String,
        remotePath: String,
        localPath: String,
        forceRelay: Bool = false
    ) async throws -> Int64 {
        guard let h = handle else { throw NSError(domain: "Qlink", code: -1, userInfo: [NSLocalizedDescriptionKey: "通信引擎未就绪"]) }
        return try await withCheckedThrowingContinuation { cont in
            DispatchQueue.global(qos: .userInitiated).async {
                var err = [CChar](repeating: 0, count: 1024)
                let bytes: Int64 = hubUrl.withCString { cHub in
                    targetId.withCString { cTarget in
                        remotePath.withCString { cRemote in
                            localPath.withCString { cLocal in
                                qlink_client_file_download(h, cHub, cTarget, cRemote, cLocal, forceRelay, &err, err.count)
                            }
                        }
                    }
                }
                if bytes == -2 {
                    cont.resume(returning: -2)
                } else if bytes < 0 {
                    let msg = String(cString: err)
                    cont.resume(throwing: NSError(domain: "Qlink", code: -1, userInfo: [NSLocalizedDescriptionKey: msg.isEmpty ? "下载失败" : msg]))
                } else {
                    cont.resume(returning: bytes)
                }
            }
        }
    }

    func uploadLocalFile(
        hubUrl: String,
        targetId: String,
        localPath: String,
        remotePath: String,
        forceRelay: Bool = false
    ) async throws -> Int64 {
        guard let h = handle else { throw NSError(domain: "Qlink", code: -1, userInfo: [NSLocalizedDescriptionKey: "通信引擎未就绪"]) }
        return try await withCheckedThrowingContinuation { cont in
            DispatchQueue.global(qos: .userInitiated).async {
                var err = [CChar](repeating: 0, count: 1024)
                let bytes: Int64 = hubUrl.withCString { cHub in
                    targetId.withCString { cTarget in
                        localPath.withCString { cLocal in
                            remotePath.withCString { cRemote in
                                qlink_client_file_upload(h, cHub, cTarget, cLocal, cRemote, forceRelay, &err, err.count)
                            }
                        }
                    }
                }
                if bytes == -2 {
                    cont.resume(returning: -2)
                } else if bytes < 0 {
                    let msg = String(cString: err)
                    cont.resume(throwing: NSError(domain: "Qlink", code: -1, userInfo: [NSLocalizedDescriptionKey: msg.isEmpty ? "上传失败" : msg]))
                } else {
                    cont.resume(returning: bytes)
                }
            }
        }
    }

    func pauseFileTransfer() {
        if let h = handle {
            qlink_client_file_pause(h)
        }
    }

    // MARK: - Network Diagnostics, WoL, Proxy & Host Policy FFI

    nonisolated static func sendWol(mac: String, broadcastIp: String? = nil) async throws {
        let trimmedMac = mac.trimmingCharacters(in: .whitespacesAndNewlines)
        let trimmedBroadcast = broadcastIp?.trimmingCharacters(in: .whitespacesAndNewlines)
        try await withCheckedThrowingContinuation { (cont: CheckedContinuation<Void, Error>) in
            DispatchQueue.global(qos: .userInitiated).async {
                var errBuf = [CChar](repeating: 0, count: 512)
                let rc: Int32 = trimmedMac.withCString { cMac in
                    if let b = trimmedBroadcast, !b.isEmpty {
                        return b.withCString { cBcast in
                            qlink_net_send_wol(cMac, cBcast, &errBuf, errBuf.count)
                        }
                    } else {
                        return qlink_net_send_wol(cMac, nil, &errBuf, errBuf.count)
                    }
                }
                if rc == 0 {
                    cont.resume(returning: ())
                } else {
                    let msg = String(cString: errBuf)
                    cont.resume(throwing: NSError(
                        domain: "QlinkNet",
                        code: Int(rc),
                        userInfo: [NSLocalizedDescriptionKey: msg.isEmpty ? "发送 WoL 魔术包失败" : msg]
                    ))
                }
            }
        }
    }

    func sendWol(mac: String, broadcastIp: String? = nil) async throws {
        try await Self.sendWol(mac: mac, broadcastIp: broadcastIp)
    }

    nonisolated static func runNetworkDiagnostics(hubUrl: String, stunAddr: String? = nil) async throws -> NetworkDiagReport {
        let trimmedHub = hubUrl.trimmingCharacters(in: .whitespacesAndNewlines)
        let trimmedStun = stunAddr?.trimmingCharacters(in: .whitespacesAndNewlines)
        return try await withCheckedThrowingContinuation { cont in
            DispatchQueue.global(qos: .userInitiated).async {
                let cap = 64 * 1024
                var outBuf = [CChar](repeating: 0, count: cap)
                let rc: Int32 = trimmedHub.withCString { cHub in
                    if let s = trimmedStun, !s.isEmpty {
                        return s.withCString { cStun in
                            qlink_net_run_diagnostics(cHub, cStun, &outBuf, cap)
                        }
                    } else {
                        return qlink_net_run_diagnostics(cHub, nil, &outBuf, cap)
                    }
                }
                let text = String(cString: outBuf)
                guard rc >= 0 else {
                    cont.resume(throwing: NSError(
                        domain: "QlinkNet",
                        code: Int(rc),
                        userInfo: [NSLocalizedDescriptionKey: text.isEmpty ? "网络诊断失败 (code=\(rc))" : text]
                    ))
                    return
                }
                guard let data = text.data(using: .utf8),
                      let report = try? JSONDecoder().decode(NetworkDiagReport.self, from: data) else {
                    cont.resume(throwing: NSError(
                        domain: "QlinkNet",
                        code: -10,
                        userInfo: [NSLocalizedDescriptionKey: "网络诊断结果解析失败"]
                    ))
                    return
                }
                cont.resume(returning: report)
            }
        }
    }

    func runNetworkDiagnostics(hubUrl: String, stunAddr: String? = nil) async throws -> NetworkDiagReport {
        try await Self.runNetworkDiagnostics(hubUrl: hubUrl, stunAddr: stunAddr)
    }

    nonisolated static func getLocalMacAddresses() -> [LocalNetworkInterface] {
        let cap = 32 * 1024
        var outBuf = [CChar](repeating: 0, count: cap)
        let rc = qlink_net_get_local_macs(&outBuf, cap)
        guard rc >= 0,
              let data = String(cString: outBuf).data(using: .utf8),
              let list = try? JSONDecoder().decode([LocalNetworkInterface].self, from: data) else {
            return []
        }
        return list
    }

    func getLocalMacAddresses() -> [LocalNetworkInterface] {
        Self.getLocalMacAddresses()
    }

    nonisolated static func setProxyUrl(_ proxyUrl: String?) {
        let trimmed = proxyUrl?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        if trimmed.isEmpty {
            qlink_net_set_proxy_url(nil)
        } else {
            trimmed.withCString { qlink_net_set_proxy_url($0) }
        }
    }

    func setProxyUrl(_ proxyUrl: String?) {
        Self.setProxyUrl(proxyUrl)
    }

    nonisolated static func testProxyConnection(proxyUrl: String, targetWsUrl: String) async throws -> ProxyTestReport {
        let trimmedProxy = proxyUrl.trimmingCharacters(in: .whitespacesAndNewlines)
        let trimmedTarget = targetWsUrl.trimmingCharacters(in: .whitespacesAndNewlines)
        return try await withCheckedThrowingContinuation { cont in
            DispatchQueue.global(qos: .userInitiated).async {
                let cap = 16 * 1024
                var outBuf = [CChar](repeating: 0, count: cap)
                let rc: Int32 = trimmedProxy.withCString { cProxy in
                    trimmedTarget.withCString { cTarget in
                        qlink_net_test_proxy(cProxy, cTarget, &outBuf, cap)
                    }
                }
                let text = String(cString: outBuf)
                if let data = text.data(using: .utf8),
                   let report = try? JSONDecoder().decode(ProxyTestReport.self, from: data) {
                    cont.resume(returning: report)
                    return
                }
                cont.resume(throwing: NSError(
                    domain: "QlinkNet",
                    code: Int(rc),
                    userInfo: [NSLocalizedDescriptionKey: text.isEmpty ? "代理连通性测试失败 (code=\(rc))" : text]
                ))
            }
        }
    }

    func testProxyConnection(proxyUrl: String, targetWsUrl: String) async throws -> ProxyTestReport {
        try await Self.testProxyConnection(proxyUrl: proxyUrl, targetWsUrl: targetWsUrl)
    }

    nonisolated static func setHostPolicyFlags(
        host: OpaquePointer?,
        allowRemoteAssist: Bool,
        allowFileTransfer: Bool,
        clipboardMode: UInt32
    ) {
        guard let host else { return }
        qlink_host_set_policy_flags(host, allowRemoteAssist, allowFileTransfer, clipboardMode)
    }

    func setHostPolicyFlags(
        host: OpaquePointer?,
        allowRemoteAssist: Bool,
        allowFileTransfer: Bool,
        clipboardMode: UInt32
    ) {
        Self.setHostPolicyFlags(
            host: host,
            allowRemoteAssist: allowRemoteAssist,
            allowFileTransfer: allowFileTransfer,
            clipboardMode: clipboardMode
        )
    }

    func disconnect() {
        pendingConnectRequest = nil
        DevTelemetry.log(level: "INFO", domain: "ffi.session", action: "disconnect", outcome: "ok", phase: "DISCONNECTING")
        setMicCaptureEnabled(false, deactivateOnStop: true, notifyIfActive: true)
        audioEngine.resetForNewSession()
        videoController.resetForNewSession()
        isConnected = false
        hasFirstVideoFrame = false
        hostSessionLocked = false
        hostRunningAsSystem = true
        hostAppVersion = ""
        hostOsPlatform = ""
        lastUpdateResult = ""
        captureBlockedReason = ""
        lastFrameCursorOmitted = false
        hasVideoFrameCursorOmittedState = false
        lastAutoUnlockFeedback = nil
        lastTelemetryAt = .distantPast
        lastTelemetryExAt = .distantPast
        ptyConnected = false
        authChallengeRequired = false
        authRejectedMessage = nil
        if let h = handle {
            ffiControlQueue.async {
                // Keep event_callback alive for standalone tools (Terminal / File Transfer)
                // opened from Device Detail after disconnecting desktop; cleared only in deinit.
                qlink_client_disconnect(h)
            }
        }
    }

    deinit {
        pathMonitor.cancel()
        mediaCallbacks.rawHandle = nil
        if let h = handle {
            ffiControlQueue.sync {
                qlink_client_set_event_callback(h, nil, nil)
                qlink_client_destroy(h)
            }
        }
    }
}
