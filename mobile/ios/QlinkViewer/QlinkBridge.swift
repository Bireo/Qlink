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
        entries = try c.decode([RemoteDirEntry].self, forKey: .entries)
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

/// One complete, current-ticket raw HostStatus. Network telemetry may refresh
/// separately; it cannot manufacture a new encoder or display-topology receipt.
struct HostResolutionReceipt: Equatable {
    let observedAt: Date
    let width: UInt32
    let height: UInt32
    let displayIndex: UInt32
    let encoderName: String
    let displays: [RemoteDisplayInfo]

    static func read(_ event: [String: Any], displays: [RemoteDisplayInfo], observedAt: Date) -> Self? {
        func u32(_ key: String) -> UInt32? {
            guard let n = event[key] as? NSNumber, let v = UInt32(exactly: n.int64Value),
                  n.doubleValue == Double(v) else { return nil }
            return v
        }
        guard event["auth_accepted"] as? Bool == true,
              let w = u32("host_reported_active_width"), w >= 320,
              let h = u32("host_reported_active_height"), h >= 240,
              let i = u32("host_reported_active_display"),
              let encoder = event["host_reported_encoder_name"] as? String,
              !encoder.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty,
              displays.filter({ $0.index == i }).count == 1 else { return nil }
        return Self(observedAt: observedAt, width: w, height: h, displayIndex: i,
                    encoderName: encoder, displays: displays)
    }
}

struct RemoteTelemetry: Equatable {
    var routeName: String = "智能选路中"
    var isRelayOnly: Bool = false
    var fps: Float = 0 // Received compressed frames, not displayed frames.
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
        // Numeric compatibility only: display labels use the optional for unknown vs. zero.
        renderedFps ?? 0
    }

    var segmentedSumMs: Float {
        capP50Ms + encP50Ms + netFecP50Ms + decP50Ms + presentP50Ms
    }

    var displayFrameDelayMs: Float {
        if frameDelayMs > 0.5 { return frameDelayMs }
        return segmentedSumMs
    }
}

/// One challenge from a particular native desktop request and transport; the UI must
/// retain the receipt associated with the displayed prompt rather than fetch a newer one.
struct AssistChallengeReceipt: Hashable {
    let connectionEpoch: UInt64
    let transportAttempt: UInt64
    let challengeGeneration: UInt64

    static func read(_ event: [String: Any]) -> Self? {
        func positive(_ key: String) -> UInt64? {
            guard let n = event[key] as? NSNumber, n.doubleValue.isFinite, n.doubleValue > 0,
                  n.uint64Value > 0, n.doubleValue == Double(n.uint64Value) else { return nil }
            return n.uint64Value
        }
        guard let epoch = positive("connection_epoch"), let attempt = positive("transport_attempt"),
              let challenge = positive("challenge_generation") else { return nil }
        return Self(connectionEpoch: epoch, transportAttempt: attempt, challengeGeneration: challenge)
    }
}

enum PtySessionPhase: Equatable {
    case idle, opening, ready, failed, exited
}

struct PortForwardEntry: Identifiable, Equatable {
    let localPort: UInt16
    let remoteHost: String
    let remotePort: UInt16
    let summary: String
    let toolsGeneration: UInt64?
    let operationID = UUID()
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
    // Legacy/optimistic rows are explicitly unconfirmed until native reports their generation.
    var toolsGeneration: UInt64? = nil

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

/// Delta interval on one AVFoundation renderer only. Missing samples, first observation,
/// counter regressions, and long suspension gaps are unknown, not zero frames per second.
private struct RendererCadence {
    private var last: (layer: ObjectIdentifier, count: Int, time: TimeInterval)?
    mutating func reset() { last = nil }
    mutating func observe(layer: ObjectIdentifier, count: Int?, at: TimeInterval) -> Float? {
        guard let count, count >= 0, at.isFinite else { reset(); return nil }
        let previous = last
        last = (layer, count, at)
        guard let previous, previous.layer == layer, count >= previous.count,
              at - previous.time >= 0.25, at - previous.time <= 1.5 else { return nil }
        let fps = Double(count - previous.count) / (at - previous.time)
        return fps.isFinite && fps <= 1000 ? Float(fps) : nil
    }
}

/// Desktop diagnostics arrive on the client's event channel, also used by independent tools.
private struct DesktopEventFence {
    struct Stamp {
        let epoch: UInt64
        let attempt: UInt64
        let phase: Int // connecting -> connected -> closed
        let sid: String?
        init?(_ event: [String: Any]) {
            guard let ep = (event["connection_epoch"] as? NSNumber)?.uint64Value, ep > 0,
                  let attempt = (event["transport_attempt"] as? NSNumber)?.uint64Value,
                  let name = event["phase"] as? String else { return nil }
            switch name {
            case "connecting": phase = 0
            case "connected": phase = 1
            case "closed": phase = 2
            default: return nil
            }
            epoch = ep; self.attempt = attempt; sid = event["session_id"] as? String
            if phase == 1 && (sid?.isEmpty != false) { return nil }
        }
        func follows(_ previous: Stamp?) -> Bool {
            guard let previous else { return true }
            if epoch != previous.epoch { return epoch > previous.epoch }
            if attempt != previous.attempt { return attempt > previous.attempt }
            return phase >= previous.phase
        }
    }
    private var expected: UInt64?
    private var stamp: Stamp?
    var isBound: Bool { expected != nil }
    var isClosed: Bool { isBound && stamp?.epoch == expected && stamp?.phase == 2 }
    mutating func bind(_ epoch: UInt64) {
        expected = epoch
        if stamp?.epoch != epoch { stamp = nil }
    }
    @discardableResult mutating func update(_ value: Stamp) -> Bool {
        guard (expected == nil || expected == value.epoch), value.follows(stamp) else { return false }
        stamp = value
        return true
    }
    func accepts(_ event: [String: Any]) -> Bool {
        guard let expected, let stamp, stamp.phase == 1, stamp.epoch == expected,
              let ep = (event["connection_epoch"] as? NSNumber)?.uint64Value,
              let attempt = (event["transport_attempt"] as? NSNumber)?.uint64Value,
              let sid = event["session_id"] as? String else { return false }
        return ep == expected && attempt == stamp.attempt && sid == stamp.sid
    }
}

/// Native PTY epochs guard transport work; the caller ticket additionally fences events
/// already queued for MainActor delivery before close or a new device selection. This is
/// local correlation only, not authorization, and never changes the Host session id.
private struct PtyEventFence {
    private(set) var requestTicket: UInt64 = 0
    private(set) var sessionId: String?
    private var acceptedEpoch: UInt64?
    private var latestEpoch: UInt64 = 0

    mutating func begin(ticket: UInt64, sessionId: String) {
        precondition(ticket != 0)
        requestTicket = ticket
        self.sessionId = sessionId
        acceptedEpoch = nil
    }

    mutating func invalidate() {
        requestTicket = 0
        sessionId = nil
        acceptedEpoch = nil
    }

    mutating func accepts(kind: String, event: [String: Any]) -> Bool {
        func positive(_ key: String) -> UInt64? {
            guard let n = event[key] as? NSNumber, n.doubleValue.isFinite, n.doubleValue > 0,
                  n.uint64Value > 0, n.doubleValue == Double(n.uint64Value) else { return nil }
            return n.uint64Value
        }
        guard requestTicket != 0, let sessionId,
              let sid = event["session_id"] as? String, sid == sessionId,
              let ticket = positive("request_ticket"), ticket == requestTicket,
              let epoch = positive("pty_epoch") else { return false }
        if kind == "pty_opening" {
            guard acceptedEpoch == nil, epoch > latestEpoch else { return false }
            acceptedEpoch = epoch
            latestEpoch = epoch
            return true
        }
        guard epoch == acceptedEpoch else { return false }
        switch kind {
        case "pty_ready", "pty_output": return true
        case "pty_error", "pty_exit":
            invalidate()
            return true
        default: return false
        }
    }
}

/// A local terminal view can disappear after a replacement with the same Host session id
/// attaches. Match the view identity as well as the native caller request, without changing
/// persistent terminal semantics on the Host.
private struct PtyViewIdentity {
    let targetId: String
    let sessionId: String
    let owner: UUID?
    let requestTicket: UInt64

    func matches(targetId: String?, sessionId: String?, owner: UUID?, requestTicket: UInt64?) -> Bool {
        if let targetId, self.targetId != targetId { return false }
        if let sessionId, self.sessionId != sessionId { return false }
        if let owner, self.owner != owner { return false }
        if let requestTicket, requestTicket == 0 || self.requestTicket != requestTicket { return false }
        return true
    }
}

typealias ScopedMicGenerationControl = (OpaquePointer, UInt64, UInt64, UInt64, Bool) -> Int32
typealias ScopedMicGenerationWriter = (OpaquePointer, UnsafePointer<Int16>, Int, UInt64, UInt64, UInt64) -> Int32

/// One native desktop transport captured at CONNECTED, never looked up from a later
/// bridge state. Revocation fences outstanding feedback before client destruction;
/// native scoped APIs also compare the immutable request epoch and transport attempt.
final class DesktopMediaLane: @unchecked Sendable {
    let connectionEpoch: UInt64
    let transportAttempt: UInt64
    private let lock = NSLock()
    private var handle: OpaquePointer?
    // Reserved locally before asking permission; enabled natively only after permission is granted.
    private var nextMicGeneration: UInt64 = 0
    private var activeMicGeneration: UInt64?
    private var nativeMicEnabled = false
    private var micGenerationControl: ScopedMicGenerationControl?

    init(handle: OpaquePointer, connectionEpoch: UInt64, transportAttempt: UInt64) {
        self.handle = handle
        self.connectionEpoch = connectionEpoch
        self.transportAttempt = transportAttempt
    }

    var isActive: Bool {
        lock.lock(); defer { lock.unlock() }
        return handle != nil
    }

    func withHandle(_ body: (OpaquePointer, UInt64, UInt64) -> Void) {
        lock.lock(); defer { lock.unlock() }
        guard let handle, connectionEpoch != 0, transportAttempt != 0 else { return }
        body(handle, connectionEpoch, transportAttempt)
    }

    func reserveMicCapture(control: @escaping ScopedMicGenerationControl,
                           onNativeStale: (@Sendable (DesktopMicCaptureReceipt) -> Void)? = nil) -> DesktopMicCaptureReceipt? {
        lock.lock(); defer { lock.unlock() }
        guard handle != nil, connectionEpoch != 0, transportAttempt != 0,
              activeMicGeneration == nil, nextMicGeneration < UInt64.max else { return nil }
        nextMicGeneration += 1
        activeMicGeneration = nextMicGeneration
        nativeMicEnabled = false
        micGenerationControl = control
        return DesktopMicCaptureReceipt(lane: self, generation: nextMicGeneration, onNativeStale: onNativeStale)
    }

    fileprivate func micReceiptIsActive(_ generation: UInt64) -> Bool {
        lock.lock(); defer { lock.unlock() }
        return handle != nil && activeMicGeneration == generation
    }

    fileprivate func activateMic(_ generation: UInt64) -> Bool {
        lock.lock(); defer { lock.unlock() }
        guard let h = handle, activeMicGeneration == generation, let control = micGenerationControl else { return false }
        if nativeMicEnabled { return true }
        guard control(h, connectionEpoch, transportAttempt, generation, true) == 0 else {
            activeMicGeneration = nil
            micGenerationControl = nil
            return false
        }
        nativeMicEnabled = true
        return true
    }

    fileprivate func withMicHandle(_ generation: UInt64,
                                   _ body: (OpaquePointer, UInt64, UInt64, UInt64) -> Int32) -> Int32? {
        lock.lock(); defer { lock.unlock() }
        guard let h = handle, activeMicGeneration == generation, nativeMicEnabled else { return nil }
        return body(h, connectionEpoch, transportAttempt, generation)
    }

    @discardableResult
    fileprivate func revokeMic(_ generation: UInt64) -> Bool {
        lock.lock(); defer { lock.unlock() }
        // A delayed old tap, permission callback or stop may not disable a replacement generation.
        guard activeMicGeneration == generation else { return false }
        let wasEnabled = nativeMicEnabled
        let control = micGenerationControl
        activeMicGeneration = nil
        nativeMicEnabled = false
        micGenerationControl = nil
        if wasEnabled, let h = handle, let control {
            _ = control(h, connectionEpoch, transportAttempt, generation, false)
        }
        return true
    }

    func revoke() {
        lock.lock()
        // A transport callback is already a native transport boundary; never call back into Rust
        // from that boundary while its callback may hold a native lock. Explicit local stop,
        // disconnect, replacement and destroy synchronously disable the old generation first.
        activeMicGeneration = nil
        nativeMicEnabled = false
        micGenerationControl = nil
        handle = nil
        lock.unlock()
    }
}

/// An immutable capture-generation receipt. It cannot acquire another native handle or transport.
final class DesktopMicCaptureReceipt: @unchecked Sendable {
    private let lane: DesktopMediaLane
    let generation: UInt64
    private let onNativeStale: (@Sendable (DesktopMicCaptureReceipt) -> Void)?

    fileprivate init(lane: DesktopMediaLane, generation: UInt64,
                     onNativeStale: (@Sendable (DesktopMicCaptureReceipt) -> Void)?) {
        self.lane = lane
        self.generation = generation
        self.onNativeStale = onNativeStale
    }

    var isActive: Bool { lane.micReceiptIsActive(generation) }
    func activate() -> Bool { lane.activateMic(generation) }
    @discardableResult func revoke() -> Bool { lane.revokeMic(generation) }

    @discardableResult
    func send(_ ptr: UnsafePointer<Int16>, sampleCount: Int, using writer: ScopedMicGenerationWriter) -> Bool {
        guard sampleCount > 0 else { return false }
        guard let result = lane.withMicHandle(generation, { h, epoch, attempt, micGeneration in
            writer(h, ptr, sampleCount, epoch, attempt, micGeneration)
        }) else { return false }
        // Native rejected this original generation. Only the winning local retirement schedules
        // UI-owner cleanup; duplicate/late callbacks cannot stop another microphone invocation.
        if result == 1, revoke() { onNativeStale?(self) }
        return result == 0
    }
}

/// C stores this opaque integer but never dereferences it. Old asynchronous callbacks can
/// safely look up a revoked ticket without touching a freed Swift object or a newer desktop.
private final class DesktopCallbackTicket: @unchecked Sendable {
    private static let registryLock = NSLock()
    private static var sequence: UInt = 0
    private static var registry: [UInt: DesktopCallbackTicket] = [:]
    let id: UInt
    weak var bridge: QlinkBridge?
    private let deliveryLock = NSLock()
    private var active = true
    private var transportUp = false
    private let mediaHandle: OpaquePointer?
    private var mediaLane: DesktopMediaLane?

    private init(_ id: UInt, _ bridge: QlinkBridge, mediaHandle: OpaquePointer?) {
        self.id = id; self.bridge = bridge; self.mediaHandle = mediaHandle
    }
    static func make(_ bridge: QlinkBridge, mediaHandle: OpaquePointer? = nil) -> DesktopCallbackTicket {
        registryLock.lock(); defer { registryLock.unlock() }
        sequence += 1
        let ticket = DesktopCallbackTicket(sequence, bridge, mediaHandle: mediaHandle)
        registry[sequence] = ticket
        return ticket
    }
    static func lookup(_ opaque: UnsafeMutableRawPointer?) -> DesktopCallbackTicket? {
        guard let opaque else { return nil }
        registryLock.lock(); defer { registryLock.unlock() }
        return registry[UInt(bitPattern: opaque)]
    }
    @discardableResult
    func transition(up: Bool, makeLane: ((OpaquePointer) -> DesktopMediaLane)? = nil,
                    resetIfNeeded: () -> Void) -> DesktopMediaLane? {
        deliveryLock.lock(); defer { deliveryLock.unlock() }
        guard active else { return nil }
        guard transportUp != up else { return mediaLane }
        transportUp = up
        if up {
            if let mediaHandle, let makeLane { mediaLane = makeLane(mediaHandle) }
        } else {
            mediaLane?.revoke()
            mediaLane = nil
            resetIfNeeded()
        }
        return mediaLane
    }
    func withMedia(_ deliver: (QlinkBridge) -> Void) {
        deliveryLock.lock(); defer { deliveryLock.unlock() }
        if active && transportUp, let bridge { deliver(bridge) }
    }
    func withMediaLane(_ deliver: (QlinkBridge, DesktopMediaLane) -> Void) {
        deliveryLock.lock(); defer { deliveryLock.unlock() }
        if active && transportUp, let bridge, let mediaLane { deliver(bridge, mediaLane) }
    }
    func revoke() {
        Self.registryLock.lock()
        Self.registry[id] = nil
        Self.registryLock.unlock()
        // Wait only for an already admitted media handoff; socket shutdown is not involved.
        deliveryLock.lock()
        active = false
        mediaLane?.revoke()
        mediaLane = nil
        deliveryLock.unlock()
    }
}

/// Full account logout revokes queued standalone-tool work without waiting for a transfer.
/// A desktop-only disconnect intentionally leaves this scope intact.
fileprivate final class ToolAccountScope: @unchecked Sendable {
    private let lock = NSLock()
    private var active = true
    private var pinnedGeneration: UInt64?
    var isActive: Bool { lock.lock(); defer { lock.unlock() }; return active }
    var nativeGeneration: UInt64? {
        lock.lock(); defer { lock.unlock() }
        return active ? pinnedGeneration : nil
    }
    @discardableResult func bind(_ generation: UInt64) -> Bool {
        lock.lock(); defer { lock.unlock() }
        // 0 is the initial valid native generation. UInt64.max is a null-handle sentinel.
        guard active, generation != UInt64.max else { return false }
        if let pinnedGeneration { return pinnedGeneration == generation }
        pinnedGeneration = generation
        return true
    }
    func revoke() { lock.lock(); active = false; lock.unlock() }
}

/// Captured at the user's action/batch, before its Task or file picker can be delayed.
/// Its account scope is immutable; an initially unbound new-login receipt can bind only
/// to that same scope after the native logout barrier, never to a replacement account.
struct ToolRequestReceipt: Sendable {
    fileprivate let scope: ToolAccountScope
    fileprivate let nativeGenerationAtCapture: UInt64?
}

/// Thread-safe holder for high-frequency media callbacks invoked directly from Rust Tokio threads.
private final class MediaCallbackBox: @unchecked Sendable {
    private let lock = NSLock()
    private var _onVideoFrame: ((_ lane: DesktopMediaLane, _ codec: UInt8, _ keyframe: Bool, _ rtpTs90k: UInt32, _ data: Data) -> Void)?
    private var _onAudioPcm: ((_ sampleRate: UInt32, _ channels: UInt16, _ pcm: [Int16]) -> Void)?
    private var _onTransportStarted: ((DesktopMediaLane) -> Void)?
    private var _onTransportEnded: (() -> Void)?
    private var _audioOutputMuted: Bool = false
    private var _lastVideoFrameAt: Date = .distantPast
    private var _rawHandle: OpaquePointer?

    /// This setter only stores an atomic network hint. Hold the handle lock
    /// until the native call returns so deinit cannot destroy it mid-update.
    func applyCellularHint(_ cellular: Bool) {
        lock.lock()
        defer { lock.unlock() }
        guard let handle = _rawHandle else { return }
        qlink_client_set_cellular_network(handle, cellular)
    }

    var onVideoFrame: ((_ lane: DesktopMediaLane, _ codec: UInt8, _ keyframe: Bool, _ rtpTs90k: UInt32, _ data: Data) -> Void)? {
        get { lock.lock(); defer { lock.unlock() }; return _onVideoFrame }
        set { lock.lock(); defer { lock.unlock() }; _onVideoFrame = newValue }
    }

    var onAudioPcm: ((_ sampleRate: UInt32, _ channels: UInt16, _ pcm: [Int16]) -> Void)? {
        get { lock.lock(); defer { lock.unlock() }; return _onAudioPcm }
        set { lock.lock(); defer { lock.unlock() }; _onAudioPcm = newValue }
    }

    var onTransportStarted: ((DesktopMediaLane) -> Void)? {
        get { lock.lock(); defer { lock.unlock() }; return _onTransportStarted }
        set { lock.lock(); defer { lock.unlock() }; _onTransportStarted = newValue }
    }

    var onTransportEnded: (() -> Void)? {
        get { lock.lock(); defer { lock.unlock() }; return _onTransportEnded }
        set { lock.lock(); defer { lock.unlock() }; _onTransportEnded = newValue }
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

/// All state is confined to the NWPathMonitor delivery queue.
private final class MobilePathObserver: @unchecked Sendable {
    private let callbacks: MediaCallbackBox
    private let queue: DispatchQueue
    private var lastRoute: String?
    private var interrupted = false
    private var pendingRoute: String?
    private var revision: UInt64 = 0

    init(callbacks: MediaCallbackBox, queue: DispatchQueue) {
        self.callbacks = callbacks
        self.queue = queue
    }

    func update(_ path: NWPath) {
        guard path.status == .satisfied else {
            // Keep the old transport alive until an actual route is usable.
            // Returning to the same Wi-Fi interface still requires a rebind.
            interrupted = true
            pendingRoute = nil
            revision &+= 1
            return
        }
        let cellular = path.usesInterfaceType(.cellular)
            && !path.usesInterfaceType(.wifi) && !path.usesInterfaceType(.wiredEthernet)
        callbacks.applyCellularHint(cellular)
        let interfaces = path.availableInterfaces.filter { path.usesInterfaceType($0.type) }
            .map { $0.name }.sorted().joined(separator: ",")
        let gateways = path.gateways.map { String(describing: $0) }.sorted().joined(separator: ",")
        let route = "\(interfaces)|\(gateways)|\(cellular)|\(path.supportsIPv4)|\(path.supportsIPv6)"
        if lastRoute == nil && !interrupted {
            lastRoute = route
            return
        }
        if lastRoute == route && !interrupted {
            pendingRoute = nil
            revision &+= 1
            return
        }
        guard pendingRoute != route else { return }
        pendingRoute = route
        revision &+= 1
        let expected = revision
        queue.asyncAfter(deadline: .now() + .milliseconds(160)) { [weak self] in
            guard let self, self.revision == expected, self.pendingRoute == route,
                  self.callbacks.rawHandle != nil else { return }
            self.pendingRoute = nil
            self.lastRoute = route
            self.interrupted = false
            qlink_client_notify_network_changed()
        }
    }
}

private final class MicPcmChunker: @unchecked Sendable {
    let chunkSamples: Int
    private let lock = NSLock()
    private var pending: [Int16] = []

    init(chunkFrames: Int = 960, channels: Int = 2) {
        self.chunkSamples = chunkFrames * channels
        self.pending.reserveCapacity(self.chunkSamples * 4)
    }

    func push(ptr: UnsafePointer<Int16>, sampleCount: Int,
              receipt: DesktopMicCaptureReceipt, using writer: ScopedMicGenerationWriter) {
        guard sampleCount > 0 else { return }
        lock.lock(); defer { lock.unlock() }
        guard receipt.isActive else {
            pending.removeAll(keepingCapacity: true)
            return
        }
        if pending.isEmpty && sampleCount == chunkSamples {
            _ = receipt.send(ptr, sampleCount: chunkSamples, using: writer)
            return
        }
        pending.append(contentsOf: UnsafeBufferPointer(start: ptr, count: sampleCount))
        var offset = 0
        while pending.count - offset >= chunkSamples {
            let accepted = pending.withUnsafeBufferPointer { buf in
                guard let base = buf.baseAddress else { return false }
                return receipt.send(base.advanced(by: offset), sampleCount: chunkSamples, using: writer)
            }
            guard accepted else {
                // Never retain a failed/stale fragment or retry it under a later generation.
                pending.removeAll(keepingCapacity: true)
                return
            }
            offset += chunkSamples
        }
        if offset > 0 { pending.removeFirst(offset) }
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
    @Published private(set) var hostResolutionReceipt: HostResolutionReceipt? = nil

    func updateHostResolutionReceipt(_ receipt: HostResolutionReceipt?) {
        if hostResolutionReceipt != receipt { hostResolutionReceipt = receipt }
    }
}

/// Swift bridge wrapping the Rust `qlink-mobile-ffi` C ABI.
@MainActor
final class QlinkBridge: ObservableObject {
    @Published var isConnected = false
    // The Rust request owns its retry/backoff budget. UI polling must not replace an
    // active request merely because the old transport or first picture is unavailable.
    @Published private(set) var connectionAttemptActive = false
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
    @Published private(set) var hostAppVersion: String = ""
    @Published var hostOsPlatform: String = ""
    @Published private(set) var lastUpdateResult: String = ""
    @Published var captureBlockedReason: String = ""
    @Published var gamepadDriverReady = false

    @Published var ptyOutput = ""
    @Published var ptyConnected = false
    @Published private(set) var ptyPhase: PtySessionPhase = .idle
    @Published var ptyError: String? = nil
    @Published var portForwards: [PortForwardEntry] = []
    @Published var authChallengeRequired = false
    @Published private(set) var assistChallengeReceipt: AssistChallengeReceipt? = nil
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
    private var micCaptureReceipt: DesktopMicCaptureReceipt? = nil
    var isMicCaptureActive: Bool {
        (desiredMicEnabled || micCaptureEngine != nil) && micCaptureReceipt?.isActive == true
    }

    private struct PendingConnectRequest {
        let hubUrl: String
        let targetId: String
        let forceRelay: Bool
        let relayAssist: Bool
        let allowPureRelay: Bool
        let allowCfRelay: Bool
    }

    private var desktopDeferredStatus: [String] = []
    private var desktopEventFence = DesktopEventFence()
    private var desktopTicket: DesktopCallbackTicket?
    private var eventTicket: DesktopCallbackTicket?
    private var toolAccountScope = ToolAccountScope()
    private var rendererSampleGeneration: UInt = 0
    private var rendererSamplePending = false
    private var rendererSampleStarted: TimeInterval = 0
    private var rendererCadence = RendererCadence()
    private var rendererIdentity: ObjectIdentifier?
    private var rendererRate: Float?
    private var isVideoPaused = false
    private var lifecycleObservers: [NSObjectProtocol] = []
    private var ptyRequestGeneration: UInt64 = 0
    private var ptyEventFence = PtyEventFence()
    private var ptyExpectedId: String? { ptyEventFence.sessionId }
    private var ptyLaunchTicket: DesktopCallbackTicket?
    private var ptyOpenInFlight = false
    private var ptyViewIdentity: PtyViewIdentity?
    private var ptyTarget: String? { ptyViewIdentity?.targetId }
    private var ptyViewOwner: UUID? { ptyViewIdentity?.owner }
    private let ptyQueue = DispatchQueue(label: "io.qlink.apple.pty.lifecycle", qos: .userInitiated)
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
    var submittedVideoReceipt: SubmittedVideoReceipt? { videoController.submittedVideoReceipt }
    var hostResolutionReceipt: HostResolutionReceipt? { telemetryStore.hostResolutionReceipt }
    var submittedFps: Float { videoController.submittedFps }
    private let ffiControlQueue = DispatchQueue(label: "io.qlink.ios.ffi.lifecycle", qos: .userInitiated)
    private let pathMonitor = NWPathMonitor()
    private let pathMonitorQueue = DispatchQueue(label: "io.qlink.ios.netmon", qos: .utility)

    nonisolated var onVideoFrame: ((_ lane: DesktopMediaLane, _ codec: UInt8, _ keyframe: Bool, _ rtpTs90k: UInt32, _ data: Data) -> Void)? {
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
        onVideoFrame = { lane, codec, keyframe, ts90k, data in
            video.enqueueAnnexB(data, keyframe: keyframe, rtpTs90k: ts90k, codec: codec, lane: lane)
        }
        let audio = audioEngine
        cbBox.onTransportStarted = { lane in
            lane.withHandle { h, epoch, attempt in
                qlink_client_record_output_for_transport(h, 5, 0, epoch, attempt)
            }
            video.activateMediaLane(lane)
        }
        cbBox.onTransportEnded = { [weak cbBox] in
            cbBox?.lastVideoFrameAt = .distantPast
            audio.resetForNewSession()
            video.resetForNewSession()
        }
        onAudioPcm = { [weak cbBox] sr, ch, samples in
            guard let cbBox, !cbBox.audioOutputMuted else { return }
            audio.writePcm(sampleRate: sr, channels: ch, samples: samples)
        }
        video.onNeedIdr = { lane in
            lane.withHandle { h, epoch, attempt in
                qlink_client_request_idr_for_transport(h, epoch, attempt)
            }
        }
        video.onRequestCodecFallback = { lane, fromCodec, toCodec, reason in
            lane.withHandle { h, epoch, attempt in
                reason.withCString { qlink_client_request_codec_fallback_for_transport(h, fromCodec, toCodec, $0, epoch, attempt) }
            }
        }
        video.onFirstFrameSubmitted = { [weak self] lane in
            // AVSampleBufferDisplayLayer confirms submission, not physical scan-out.
            lane.withHandle { h, epoch, attempt in
                qlink_client_record_output_for_transport(h, 7, 0, epoch, attempt)
            }
            Task { @MainActor in
                guard let self, self.isConnected, lane.isActive,
                      self.videoController.hasSubmittedFrame(on: lane) else { return }
                self.hasFirstVideoFrame = true
            }
        }
        self.audioEngine.isMicActiveProvider = { [weak self] in
            self?.micCaptureEngine != nil
        }
        self.videoController.onDecodeSubmit = { lane, decMs, submitMs in
            lane.withHandle { h, epoch, attempt in
                qlink_client_record_decode_present_for_transport(h, decMs, submitMs, epoch, attempt)
            }
        }
        self.videoController.onLocalFrameDropped = { lane, count in
            lane.withHandle { h, epoch, attempt in
                qlink_client_record_local_drop_for_transport(h, count, epoch, attempt)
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
                    self.toolAccountScope.bind(qlink_client_tools_generation(h))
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
                    #if os(iOS)
                    self.lifecycleObservers.append(
                        NotificationCenter.default.addObserver(
                            forName: UIApplication.didEnterBackgroundNotification,
                            object: nil,
                            queue: .main
                        ) { [weak self] _ in
                            Task { @MainActor [weak self] in
                                self?.resetRendererRate()
                            }
                        }
                    )
                    self.lifecycleObservers.append(
                        NotificationCenter.default.addObserver(
                            forName: UIApplication.willEnterForegroundNotification,
                            object: nil,
                            queue: .main
                        ) { [weak self] _ in
                            Task { @MainActor [weak self] in
                                self?.resetRendererRate()
                            }
                        }
                    )
                    #endif
                    self.reportCurrentThermalState()
                    self.lifecycleObservers.append(
                        NotificationCenter.default.addObserver(
                            forName: ProcessInfo.thermalStateDidChangeNotification,
                            object: nil,
                            queue: .main
                        ) { [weak self] _ in
                            Task { @MainActor [weak self] in
                                self?.reportCurrentThermalState()
                            }
                        }
                    )
                    self.startPathMonitor()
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
                        self.setConnectionAttemptActive(false)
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
            toolAccountScope.bind(qlink_client_tools_generation(h))
            var buf = [CChar](repeating: 0, count: 64)
            let len = qlink_client_device_id(h, &buf, buf.count)
            if len > 0 {
                self.localDeviceId = String(cString: buf)
                self.statusText = "本机就绪"
            }
            registerEventCallback(h)
            NotificationCenter.default.addObserver(
                forName: NSWindow.didMiniaturizeNotification,
                object: nil,
                queue: .main
            ) { [weak self] _ in
                Task { @MainActor [weak self] in
                    self?.resetRendererRate()
                }
            }
            NotificationCenter.default.addObserver(
                forName: NSWindow.didDeminiaturizeNotification,
                object: nil,
                queue: .main
            ) { [weak self] _ in
                Task { @MainActor [weak self] in
                    self?.resetRendererRate()
                }
            }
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
            startPathMonitor()
        }
        self.isCoreReady = true
        #endif
    }

    private func startPathMonitor() {
        let routes = MobilePathObserver(callbacks: mediaCallbacks, queue: pathMonitorQueue)
        pathMonitor.pathUpdateHandler = { path in routes.update(path) }
        pathMonitor.start(queue: pathMonitorQueue)
    }

    private func setConnectionAttemptActive(_ active: Bool) {
        if connectionAttemptActive != active { connectionAttemptActive = active }
    }

    // Host version/update evidence is specific to one desktop transport, not just its
    // device. hostStatusMessageSeq remains monotonic for the message observers.
    private func clearDesktopHostStatus() {
        if hostSessionLocked { hostSessionLocked = false }
        if !hostRunningAsSystem { hostRunningAsSystem = true }
        if !hostAppVersion.isEmpty { hostAppVersion = "" }
        if !hostOsPlatform.isEmpty { hostOsPlatform = "" }
        if !lastUpdateResult.isEmpty { lastUpdateResult = "" }
        if !captureBlockedReason.isEmpty { captureBlockedReason = "" }
        if !lastHostStatusMessage.isEmpty { lastHostStatusMessage = "" }
        telemetryStore.updateHostResolutionReceipt(nil)
        if assistChallengeReceipt != nil { assistChallengeReceipt = nil }
        if authChallengeRequired { authChallengeRequired = false }
        if !displays.isEmpty { displays = [] }
        if activeDisplayIndex != 0 { activeDisplayIndex = 0 }
        if lastFrameCursorOmitted { lastFrameCursorOmitted = false }
        hasVideoFrameCursorOmittedState = false
        if lastAutoUnlockFeedback != nil { lastAutoUnlockFeedback = nil }
    }

    private func desktopTransportUnavailable() {
        let wasConnected = isConnected
        if isConnected { isConnected = false }
        if hasFirstVideoFrame { hasFirstVideoFrame = false }
        clearDesktopHostStatus()
        lastTelemetryExAt = .distantPast
        lastTelemetryAt = .distantPast
        if wasConnected { resetRendererRate() }
        if wasConnected || desiredMicEnabled || micCaptureEngine != nil || micCaptureReceipt != nil {
            setMicCaptureEnabled(false, deactivateOnStop: true, notifyIfActive: true)
        }
    }

    private func resetRendererRate() {
        rendererSampleGeneration &+= 1
        rendererSamplePending = false
        rendererSampleStarted = 0
        rendererCadence.reset()
        rendererIdentity = nil
        rendererRate = nil
        if telemetry.renderedFps != nil { telemetry.renderedFps = nil }
    }

    /// One asynchronous snapshot per telemetry interval, never per video frame. Apple counts
    /// candidate frames and frames dropped before presentation; this is not photon latency.
    private func sampleRendererRate() {
        guard isConnected, hasFirstVideoFrame, !isVideoPaused,
              #available(iOS 17.4, macOS 14.4, *) else {
            if rendererRate != nil || telemetry.renderedFps != nil {
                resetRendererRate()
            }
            return
        }
        var laneSubmitted = false
        desktopTicket?.withMediaLane { bridge, lane in
            laneSubmitted = bridge.videoController.hasSubmittedFrame(on: lane)
        }
        if !laneSubmitted || Date().timeIntervalSince(lastVideoFrameAt) >= 1.5 {
            resetRendererRate()
            return
        }
        let now = ProcessInfo.processInfo.systemUptime
        if rendererSamplePending {
            if now - rendererSampleStarted < 2 { return }
            rendererCadence.reset(); rendererRate = nil
        }
        guard now - rendererSampleStarted >= 0.48 else { return }
        rendererSamplePending = true
        rendererSampleStarted = now
        rendererSampleGeneration &+= 1
        let generation = rendererSampleGeneration
        let layer = videoController.displayLayer
        let identity = ObjectIdentifier(layer)
        if rendererIdentity != identity {
            rendererCadence.reset(); rendererRate = nil; rendererIdentity = identity
        }
        layer.sampleBufferRenderer.loadVideoPerformanceMetrics { [weak self] metrics in
            let at = ProcessInfo.processInfo.systemUptime
            let count = metrics.flatMap { m -> Int? in
                guard m.totalNumberOfFrames >= m.numberOfDroppedFrames else { return nil }
                return m.totalNumberOfFrames - m.numberOfDroppedFrames
            }
            Task { @MainActor [weak self] in
                guard let self, self.rendererSampleGeneration == generation else { return }
                self.rendererSamplePending = false
                guard self.isConnected, !self.isVideoPaused,
                      Date().timeIntervalSince(self.lastVideoFrameAt) < 1.5,
                      ObjectIdentifier(self.videoController.displayLayer) == identity else {
                    self.resetRendererRate()
                    return
                }
                self.rendererRate = self.rendererCadence.observe(layer: identity, count: count, at: at)
            }
        }
    }

    private func registerEventCallback(_ h: OpaquePointer) {
        guard eventTicket == nil else { return }
        let token = DesktopCallbackTicket.make(self)
        eventTicket = token
        qlink_client_set_event_callback(h, UnsafeMutableRawPointer(bitPattern: token.id)) { ud, jsonPtr in
            guard let token = DesktopCallbackTicket.lookup(ud), let bridge = token.bridge, let jsonPtr else { return }
            let raw = String(cString: jsonPtr)
            DispatchQueue.main.async {
                // Full logout revokes the old callback even if an event was already queued.
                guard bridge.eventTicket === token else { return }
                bridge.handleEventJson(raw)
            }
        }
    }

    private func handleEventJson(_ raw: String) {
        guard let data = raw.data(using: .utf8),
              let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
              let kind = obj["type"] as? String else { return }

        switch kind {
        case "auth_challenge", "auth_rejected", "host_status", "clipboard", "rumble", "cursor_shape", "cursor_omitted_state":
            guard desktopTicket != nil else { return }
            if !desktopEventFence.isBound {
                // Preserve only essential early prompts while connect_ex returns its own epoch.
                // Never replay clipboard/input/rumble across a switch.
                if ["auth_challenge", "auth_rejected", "host_status"].contains(kind),
                   desktopDeferredStatus.count < 8 { desktopDeferredStatus.append(raw) }
                return
            }
            guard desktopEventFence.accepts(obj) else { return }
        default: break
        }
        if kind.hasPrefix("pty_") {
            guard ptyEventFence.accepts(kind: kind, event: obj) else { return }
        }

        switch kind {
        case "connection_lifecycle":
            guard desktopTicket != nil, let stamp = DesktopEventFence.Stamp(obj),
                  desktopEventFence.update(stamp) else { return }
            // A transport closure precedes both the core's bounded retry delay and a
            // terminal state. Keep ownership active during that interval; the typed
            // terminal callback alone ends the request. Unbound lifecycles affect only
            // the event fence until the native epoch has been read on the FFI queue.
            if desktopEventFence.isClosed {
                setConnectionAttemptActive(true)
                desktopTransportUnavailable()
            }
        case "telemetry_ex":
            guard desktopTicket != nil, isConnected, desktopEventFence.accepts(obj) else { return }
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
            if let v = (obj["rx_fps"] ?? obj["fps"]) as? NSNumber { t.fps = v.floatValue }
            if let v = obj["submitted_fps"] as? NSNumber { t.submittedFps = v.floatValue }
            sampleRendererRate()
            t.renderedFps = rendererRate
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
                if assistChallengeReceipt != nil { assistChallengeReceipt = nil }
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
            if let appVer = obj["host_app_version"] as? String,
               !appVer.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty, hostAppVersion != appVer {
                hostAppVersion = appVer
            }
            if let osPlat = obj["host_os_platform"] as? String, !osPlat.isEmpty, hostOsPlatform != osPlat {
                hostOsPlatform = osPlat
            }
            if let updRes = obj["last_update_result"] as? String, (hasStructuredHostMeta || !updRes.isEmpty),
               lastUpdateResult != updRes {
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
            // Auth/control notices may carry the default empty topology and cached
            // compatibility metrics. Do not replace valid current display state with those.
            if let dispArr = obj["displays"],
               let dispData = try? JSONSerialization.data(withJSONObject: dispArr),
               let parsed = try? JSONDecoder().decode([RemoteDisplayInfo].self, from: dispData),
               !parsed.isEmpty {
                if displays != parsed { displays = parsed }
                if let d = obj["active_display"] as? NSNumber,
                   parsed.contains(where: { $0.index == d.uint32Value }), activeDisplayIndex != d.uint32Value {
                    activeDisplayIndex = d.uint32Value
                }
                telemetryStore.updateHostResolutionReceipt(HostResolutionReceipt.read(obj, displays: parsed, observedAt: Date()))
            }
            if let blocked = obj["capture_blocked_reason"] as? String, !blocked.isEmpty {
                telemetryStore.updateHostResolutionReceipt(nil)
            }

        case "auth_challenge":
            guard let receipt = AssistChallengeReceipt.read(obj) else { return }
            if assistChallengeReceipt != receipt { assistChallengeReceipt = receipt }
            if !authChallengeRequired { authChallengeRequired = true }

        case "auth_rejected":
            let msg = (obj["message"] as? String) ?? "验证码校验失败"
            authRejectedMessage = msg
            let nonAssistReject = msg.lowercased().contains("locked")
                || msg.contains("控制中")
                || msg.contains("接管")
                || msg.contains("断开")
                || msg.contains("本机")
                || msg.contains("disabled remote assistance")
            if !nonAssistReject, let receipt = AssistChallengeReceipt.read(obj) {
                if assistChallengeReceipt != receipt { assistChallengeReceipt = receipt }
                if !authChallengeRequired { authChallengeRequired = true }
            } else {
                assistChallengeReceipt = nil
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

        case "pty_opening":
            ptyConnected = false
            ptyPhase = .opening
            ptyError = nil

        case "pty_ready":
            ptyConnected = true
            ptyPhase = .ready
            ptyError = nil

        case "pty_output":
            if let chunk = obj["data"] as? String, !chunk.isEmpty {
                if !ptyConnected { ptyConnected = true }
                if ptyPhase != .ready { ptyPhase = .ready }
                if ptyError != nil { ptyError = nil }
                ptyOutput.append(chunk)
                if ptyOutput.count > 64_000 {
                    ptyOutput = String(ptyOutput.suffix(48_000))
                }
            }

        case "pty_error":
            // Keep this view's error/output readable, but the event fence already
            // invalidated the caller ticket: no later command or output can revive it.
            ptyOpenInFlight = false
            ptyConnected = false
            ptyPhase = .failed
            if let err = obj["error"] as? String {
                ptyError = err
                ptyOutput.append("\n[错误] \(err)\n")
            }

        case "file_progress":
            let toolsGeneration: UInt64?
            if let number = obj["tools_generation"] as? NSNumber {
                let generation = number.uint64Value
                guard number.doubleValue.isFinite, number.doubleValue >= 0,
                      number.doubleValue == Double(generation), generation != UInt64.max,
                      toolAccountScope.nativeGeneration == generation else { return }
                toolsGeneration = generation
            } else {
                toolsGeneration = nil
            }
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
                error: obj["error"] as? String,
                toolsGeneration: toolsGeneration
            )
            activeFileTransfer = prog

        case "pty_exit":
            // Keep this view's error/output readable, but the event fence already
            // invalidated the caller ticket: no later command or output can revive it.
            ptyOpenInFlight = false
            ptyConnected = false
            ptyPhase = .exited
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
            if isCoreReady {
                // Initialization has already completed unsuccessfully; there is no
                // pending core operation that could consume a future connect request.
                pendingConnectRequest = nil
                setConnectionAttemptActive(false)
                self.statusText = "核心初始化失败，请重试"
                return
            }
            setConnectionAttemptActive(true)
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
        setConnectionAttemptActive(true)
        setMicCaptureEnabled(false, deactivateOnStop: false, notifyIfActive: true)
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
        desktopTicket?.revoke()
        let ticket = DesktopCallbackTicket.make(self, mediaHandle: h)
        desktopTicket = ticket
        desktopEventFence = DesktopEventFence()
        desktopDeferredStatus.removeAll(keepingCapacity: true)
        if authChallengeRequired { authChallengeRequired = false }
        if authRejectedMessage != nil { authRejectedMessage = nil }
        resetRendererRate()
        isVideoPaused = false
        isConnected = false
        hasFirstVideoFrame = false
        clearDesktopHostStatus()
        lastVideoFrameAt = .distantPast
        lastTelemetryExAt = .distantPast
        lastTelemetryAt = .distantPast
        telemetry = RemoteTelemetry(routeName: "智能选路")
        statusText = "连接信令服务..."
        audioEngine.resetForNewSession()
        videoController.resetForNewSession()
        let ud = UnsafeMutableRawPointer(bitPattern: ticket.id)
        let cbs = QlinkCallbacks(
            user_data: ud,
            on_state: { ud, code, routePtr, detailPtr in
                guard let ticket = DesktopCallbackTicket.lookup(ud), let bridge = ticket.bridge else { return }
                let route = routePtr.map { String(cString: $0) } ?? ""
                let detail = detailPtr.map { String(cString: $0) } ?? ""
                // Advance the media boundary before returning to Rust; a delayed MainActor
                // callback must never erase the replacement transport's first IDR/audio block.
                let connectedLane: DesktopMediaLane?
                if code == QLINK_STATE_CONNECTED {
                    connectedLane = ticket.transition(up: true, makeLane: { h in
                        let epoch = qlink_client_connection_epoch(h)
                        let attempt = qlink_client_transport_attempt(h, epoch)
                        return DesktopMediaLane(handle: h, connectionEpoch: epoch, transportAttempt: attempt)
                    }) {}
                    // Activate the exact lane before Rust can deliver its first media unit.
                    ticket.withMediaLane { bridge, lane in bridge.mediaCallbacks.onTransportStarted?(lane) }
                } else {
                    connectedLane = nil
                }
                if code == QLINK_STATE_CONNECTING || code == QLINK_STATE_ERROR || code == QLINK_STATE_DISCONNECTED {
                    ticket.transition(up: false) {
                        bridge.mediaCallbacks.onTransportEnded?()
                    }
                }
                DispatchQueue.main.async {
                    guard bridge.desktopTicket === ticket else { return }
                    switch code {
                    case QLINK_STATE_CONNECTING_PROGRESS:
                        if !bridge.isConnected {
                            bridge.setConnectionAttemptActive(true)
                            bridge.statusText = QlinkBridge.localizeStatusDetail(detail)
                        }
                    case QLINK_STATE_CONNECTING:
                        // Typed new outer transport attempt, not an inner progress stage.
                        bridge.setConnectionAttemptActive(true)
                        bridge.desktopTransportUnavailable()
                        bridge.statusText = QlinkBridge.localizeStatusDetail(detail)
                    case QLINK_STATE_CONNECTED:
                        guard let connectedLane, connectedLane.isActive else { return }
                        let newlyConnected = !bridge.isConnected
                        bridge.isConnected = true
                        bridge.setConnectionAttemptActive(false)
                        bridge.hasFirstVideoFrame = bridge.videoController.hasSubmittedFrame(on: connectedLane)
                        var t = bridge.telemetry
                        if !route.isEmpty { t.routeName = route }
                        t.isRelayOnly = route.contains("纯中转") || route.localizedCaseInsensitiveContains("relay")
                        bridge.telemetry = t
                        bridge.statusText = "同步桌面画面..."
                        if newlyConnected && !bridge.hasFirstVideoFrame {
                            connectedLane.withHandle { h, epoch, attempt in
                                qlink_client_request_idr_for_transport(h, epoch, attempt)
                            }
                        }
                    case QLINK_STATE_ERROR:
                        bridge.setConnectionAttemptActive(false)
                        bridge.desktopTransportUnavailable()
                        ticket.revoke()
                        bridge.desktopTicket = nil
                        bridge.desktopEventFence = DesktopEventFence()
                        bridge.desktopDeferredStatus.removeAll(keepingCapacity: true)
                        bridge.statusText = QlinkBridge.localizeStatusDetail(detail)
                    case QLINK_STATE_DISCONNECTED:
                        bridge.setConnectionAttemptActive(false)
                        bridge.desktopTransportUnavailable()
                        ticket.revoke()
                        bridge.desktopTicket = nil
                        bridge.desktopEventFence = DesktopEventFence()
                        bridge.desktopDeferredStatus.removeAll(keepingCapacity: true)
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
                guard let ticket = DesktopCallbackTicket.lookup(ud), let ptr, len > 0 else { return }
                let data = Data(bytes: ptr, count: len)
                ticket.withMediaLane { bridge, lane in
                    bridge.mediaCallbacks.lastVideoFrameAt = Date()
                    bridge.mediaCallbacks.onVideoFrame?(lane, codec, keyframe, ts90k, data)
                }
            },
            on_audio_pcm: { ud, sr, ch, ptr, count in
                guard let ticket = DesktopCallbackTicket.lookup(ud), let ptr, count > 0 else { return }
                let samples = Array(UnsafeBufferPointer(start: ptr, count: count))
                ticket.withMedia { bridge in bridge.mediaCallbacks.onAudioPcm?(sr, ch, samples) }
            },
            on_telemetry: { ud, rtt, fps, kbps, fec, routeCode in
                guard let ticket = DesktopCallbackTicket.lookup(ud), let bridge = ticket.bridge else { return }
                let r: String
                let isRelay = (routeCode == QLINK_ROUTE_RELAY_BACKUP)
                switch routeCode {
                case QLINK_ROUTE_LAN_DIRECT: r = "LAN 直连"
                case QLINK_ROUTE_IPV6_DIRECT: r = "IPv6 直连"
                case QLINK_ROUTE_IPV4_P2P: r = "IPv4 P2P"
                case QLINK_ROUTE_RELAY_BACKUP: r = "纯中转 (Relay)"
                default: r = "智能选路中"
                }
                Task { @MainActor in
                    guard bridge.desktopTicket === ticket, bridge.isConnected else { return }
                    bridge.lastTelemetryAt = Date()
                    // Coalesce into a single struct assignment (and yield to telemetry_ex when fresh)
                    // so SwiftUI never re-renders 6x per 500ms tick!
                    guard Date().timeIntervalSince(bridge.lastTelemetryExAt) > 1.2 else { return }
                    var t = bridge.telemetry
                    t.routeName = r
                    t.isRelayOnly = isRelay
                    t.fps = fps
                    bridge.sampleRendererRate()
                    t.renderedFps = bridge.rendererRate
                    t.kbps = kbps
                    t.rttMs = rtt
                    t.fecRecovered = fec
                    if bridge.telemetry != t {
                        bridge.telemetry = t
                    }
                }
            }
        )
        registerEventCallback(h)
        ffiControlQueue.async {
            // Never hold the bridge's last strong reference on ffiControlQueue; deinit drains it.
            guard DesktopCallbackTicket.lookup(UnsafeMutableRawPointer(bitPattern: ticket.id)) != nil else { return }
            let rc = hubUrl.withCString { cHub in
                targetId.withCString { cTarget in
                    qlink_client_connect_ex(h, cHub, cTarget, nil, forceRelay, relayAssist, cbs)
                }
            }
            let epoch = rc == 0 ? qlink_client_connection_epoch(h) : 0
            DispatchQueue.main.async {
                guard let bridge = ticket.bridge, bridge.desktopTicket === ticket else { return }
                if rc == 0 {
                    bridge.desktopEventFence.bind(epoch)
                    if bridge.desktopEventFence.isClosed {
                        bridge.setConnectionAttemptActive(true)
                        bridge.desktopTransportUnavailable()
                    }
                    let deferred = bridge.desktopDeferredStatus
                    bridge.desktopDeferredStatus.removeAll(keepingCapacity: true)
                    for event in deferred { bridge.handleEventJson(event) }
                } else {
                    bridge.statusText = "连接参数无效 (\(rc))"
                    bridge.setConnectionAttemptActive(false)
                    bridge.desktopTransportUnavailable()
                    ticket.revoke()
                    bridge.desktopTicket = nil
                    bridge.desktopEventFence = DesktopEventFence()
                    bridge.desktopDeferredStatus.removeAll(keepingCapacity: true)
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

    @discardableResult
    func submitAssistCode(_ code: String, challenge: AssistChallengeReceipt?) -> Bool {
        guard let h = handle, let challenge, assistChallengeReceipt == challenge else { return false }
        let trimmed = code.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return false }
        let rc = trimmed.withCString {
            qlink_client_submit_assist_code_for_transport(h, $0, challenge.connectionEpoch,
                                                        challenge.transportAttempt, challenge.challengeGeneration)
        }
        guard rc == 0 else { return false }
        // A queue/response accepted by the exact native challenge is not auth success.
        // The next HostStatus or new scoped challenge supplies that result.
        assistChallengeReceipt = nil
        authRejectedMessage = nil
        authChallengeRequired = false
        return true
    }

    func setMicCaptureEnabled(_ enabled: Bool, deactivateOnStop: Bool = false, notifyIfActive: Bool = false) {
        let wasActive = desiredMicEnabled || micCaptureEngine != nil || micCaptureReceipt != nil
        // Duplicate setting synchronizations must not rotate the active receipt or repeat permission.
        // If its transport was revoked, retire it; only a subsequent explicit new enable gets a new lane.
        if enabled, desiredMicEnabled {
            if micCaptureReceipt?.isActive == true { return }
            setMicCaptureEnabled(false, deactivateOnStop: false, notifyIfActive: true)
            return
        }
        micToggleGeneration &+= 1
        let currentGen = micToggleGeneration

        if !enabled {
            // Synchronously disable the precise native mic generation before stopping the tap/engine.
            micCaptureReceipt?.revoke()
            micCaptureReceipt = nil
            desiredMicEnabled = false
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
        guard micCaptureEngine == nil, micCaptureReceipt == nil else {
            setMicCaptureEnabled(false, deactivateOnStop: false, notifyIfActive: true)
            return
        }

        // Pin the original immutable transport before an asynchronous system-permission prompt.
        // The permission completion must never acquire a later desktop lane.
        var reserved: DesktopMicCaptureReceipt?
        desktopTicket?.withMediaLane { _, lane in
            reserved = lane.reserveMicCapture(control: { h, epoch, attempt, micGeneration, enable in
                qlink_client_set_mic_generation_for_transport(h, epoch, attempt, micGeneration, enable)
            }, onNativeStale: { [weak self] stale in
                Task { @MainActor in
                    guard let self, self.micCaptureReceipt === stale else { return }
                    self.setMicCaptureEnabled(false, deactivateOnStop: !self.isConnected)
                    self.onMicCaptureStateChanged?(false, "麦克风通道已失效，请重新开启")
                }
            })
        }
        guard let receipt = reserved else {
            desiredMicEnabled = false
            onMicCaptureStateChanged?(false, "麦克风连接尚未就绪，请重试")
            return
        }
        micCaptureReceipt = receipt
        desiredMicEnabled = true
        #if os(iOS)
        let handlePermissionResult: @MainActor (Bool) -> Void = { [weak self] granted in
            guard let self, self.micToggleGeneration == currentGen, self.desiredMicEnabled,
                  self.micCaptureReceipt === receipt else { return }
            guard self.isConnected, receipt.isActive else {
                self.failMicRequest(receipt, message: "麦克风连接已变化，请重新开启")
                return
            }
            guard granted else {
                self.failMicRequest(receipt, message: "未授予麦克风权限，请在系统设置中开启",
                                    restorePlayback: true, permissionDenied: true)
                return
            }
            self.startMicEngineInternal(generation: currentGen, receipt: receipt)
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
                guard let self, self.micToggleGeneration == currentGen, self.desiredMicEnabled,
                      self.micCaptureReceipt === receipt else { return }
                guard self.isConnected, receipt.isActive else {
                    self.failMicRequest(receipt, message: "麦克风连接已变化，请重新开启")
                    return
                }
                guard granted else {
                    self.failMicRequest(receipt, message: "未授予麦克风权限，请在系统设置中开启",
                                        permissionDenied: true)
                    return
                }
                self.startMicEngineInternal(generation: currentGen, receipt: receipt)
            }
        }
        #endif
    }

    private func failMicRequest(_ receipt: DesktopMicCaptureReceipt, message: String,
                                restorePlayback: Bool = false, permissionDenied: Bool = false) {
        guard micCaptureReceipt === receipt else { return }
        receipt.revoke()
        micCaptureReceipt = nil
        desiredMicEnabled = false
        if restorePlayback { audioEngine.restorePlaybackCategoryIfNeeded(reactivate: isConnected) }
        if permissionDenied { onMicPermissionDenied?() }
        onMicCaptureStateChanged?(false, message)
    }

    private func startMicEngineInternal(generation: UInt64, receipt: DesktopMicCaptureReceipt) {
        guard micToggleGeneration == generation, desiredMicEnabled, micCaptureEngine == nil,
              micCaptureReceipt === receipt else { return }
        guard isConnected, receipt.isActive else {
            failMicRequest(receipt, message: "麦克风连接已变化，请重新开启")
            return
        }
        #if os(iOS)
        let session = AVAudioSession.sharedInstance()
        do {
            try session.setCategory(.playAndRecord, mode: .voiceChat, options: [.defaultToSpeaker, .allowBluetooth, .mixWithOthers])
            try session.setActive(true)
        } catch {
            failMicRequest(receipt, message: "麦克风音频会话初始化失败", restorePlayback: true)
            return
        }
        #endif
        let engine = AVAudioEngine()
        let input = engine.inputNode
        let hwFormat = input.inputFormat(forBus: 0)
        guard hwFormat.sampleRate > 0 else {
            failMicRequest(receipt, message: "麦克风初始化失败", restorePlayback: true)
            return
        }
        guard let dstFormat = AVAudioFormat(commonFormat: .pcmFormatInt16, sampleRate: 48_000, channels: 2, interleaved: true),
              let converter = AVAudioConverter(from: hwFormat, to: dstFormat) else {
            failMicRequest(receipt, message: "麦克风音频格式不支持", restorePlayback: true)
            return
        }

        // Native generation activation is a mandatory synchronous gate BEFORE any audio tap.
        guard receipt.activate() else {
            failMicRequest(receipt, message: "麦克风通道未就绪，请重新开启", restorePlayback: true)
            return
        }
        let chunker = MicPcmChunker(chunkFrames: 960, channels: 2)
        Self.installMicTap(
            input: input,
            hwFormat: hwFormat,
            dstFormat: dstFormat,
            converter: converter,
            chunker: chunker,
            receipt: receipt
        )
        do {
            // The transport may have ended while the tap was being installed.
            guard receipt.isActive else {
                input.removeTap(onBus: 0)
                engine.stop()
                failMicRequest(receipt, message: "麦克风连接已变化，请重新开启", restorePlayback: true)
                return
            }
            try engine.start()
            guard receipt.isActive else {
                receipt.revoke()
                input.removeTap(onBus: 0)
                engine.stop()
                failMicRequest(receipt, message: "麦克风连接已变化，请重新开启", restorePlayback: true)
                return
            }
            micCaptureEngine = engine
            onMicCaptureStateChanged?(true, nil)
        } catch {
            receipt.revoke()
            input.removeTap(onBus: 0)
            engine.stop()
            failMicRequest(receipt, message: "麦克风启动失败", restorePlayback: true)
        }
    }

    nonisolated private static func installMicTap(
        input: AVAudioInputNode,
        hwFormat: AVAudioFormat,
        dstFormat: AVAudioFormat,
        converter: AVAudioConverter,
        chunker: MicPcmChunker,
        receipt: DesktopMicCaptureReceipt
    ) {
        input.installTap(onBus: 0, bufferSize: 960, format: hwFormat) { buffer, _ in
            // A callback retained by CoreAudio after toggle-off/transport close is harmless.
            guard receipt.isActive else { return }
            let outFrames = AVAudioFrameCount(Double(buffer.frameLength) * (48_000.0 / hwFormat.sampleRate) + 32)
            guard let outBuf = AVAudioPCMBuffer(pcmFormat: dstFormat, frameCapacity: max(960, outFrames)) else { return }
            var provided = false
            var convErr: NSError?
            let status = converter.convert(to: outBuf, error: &convErr) { _, outStatus in
                if provided {
                    outStatus.pointee = .noDataNow
                    return nil
                }
                provided = true
                outStatus.pointee = .haveData
                return buffer
            }
            let frames = Int(outBuf.frameLength)
            guard status != .error, convErr == nil, frames > 0, let ptr = outBuf.int16ChannelData?[0] else { return }
            chunker.push(ptr: ptr, sampleCount: frames * 2, receipt: receipt) { h, samples, count, epoch, attempt, generation in
                qlink_client_send_mic_pcm_for_transport_generation(h, samples, count, epoch, attempt, generation)
            }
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
        isVideoPaused = paused
        resetRendererRate()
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
        // This legacy Swift entry remains callable, but cannot bypass current mic permission,
        // receipt and native generation. No production caller uses this direct helper today.
        guard desiredMicEnabled, micCaptureEngine != nil, let receipt = micCaptureReceipt,
              receipt.isActive, !pcm.isEmpty else { return }
        pcm.withUnsafeBufferPointer { buf in
            if let ptr = buf.baseAddress {
                receipt.send(ptr, sampleCount: buf.count) { h, samples, count, epoch, attempt, generation in
                    qlink_client_send_mic_pcm_for_transport_generation(h, samples, count, epoch, attempt, generation)
                }
            }
        }
    }
    func retryStartupRelay() -> Bool {
        var queued = false
        desktopTicket?.withMediaLane { _, lane in
            lane.withHandle { h, epoch, attempt in
                queued = qlink_client_retry_startup_relay_for_transport(h, epoch, attempt)
            }
        }
        return queued
    }

    func requestIdr() {
        desktopTicket?.withMediaLane { _, lane in
            lane.withHandle { h, epoch, attempt in qlink_client_request_idr_for_transport(h, epoch, attempt) }
        }
    }

    func setQualityIntent(mode: Int32, manualBitrateKbps: UInt32 = 0, maxFps: UInt32 = 60, manualScalePct: UInt32 = 100, allow444: Bool = false) {
        guard let h = handle else { return }
        qlink_client_set_quality_intent(h, mode, manualBitrateKbps, maxFps, manualScalePct, allow444)
    }

    func requestCodecFallback(fromCodec: UInt8, toCodec: UInt8, reason: String) {
        desktopTicket?.withMediaLane { _, lane in
            lane.withHandle { h, epoch, attempt in
                reason.withCString { qlink_client_request_codec_fallback_for_transport(h, fromCodec, toCodec, $0, epoch, attempt) }
            }
        }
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

    @discardableResult private func advancePtyRequestGeneration() -> UInt64 {
        ptyRequestGeneration &+= 1
        if ptyRequestGeneration == 0 { ptyRequestGeneration = 1 }
        return ptyRequestGeneration
    }

    /// View-owner identity is local (never sent to the Host), so a recreated window/sheet
    /// with the same persistent Host terminal id cannot inherit another view's command rights.
    func ptyMatches(targetId: String, sessionId: String = QlinkBridge.defaultPtySessionId,
                    owner: UUID? = nil, requestTicket: UInt64? = nil) -> Bool {
        ptyCallerMatches(targetId: targetId, sessionId: sessionId, owner: owner, requestTicket: requestTicket)
    }

    private func ptyCallerMatches(targetId: String?, sessionId: String?, owner: UUID?, requestTicket: UInt64?,
                                  requireActiveTicket: Bool = true) -> Bool {
        // No scope is the explicit app-wide legacy cleanup path; normal terminal
        // views always supply their own target, session and local UUID.
        if targetId == nil && sessionId == nil && owner == nil && requestTicket == nil { return true }
        guard let identity = ptyViewIdentity,
              identity.matches(targetId: targetId, sessionId: sessionId, owner: owner, requestTicket: requestTicket) else { return false }
        if requireActiveTicket, let requestTicket, ptyEventFence.requestTicket != requestTicket { return false }
        return true
    }

    func openPty(hubUrl: String, targetId: String, sessionId: String = QlinkBridge.defaultPtySessionId,
                 cols: UInt16 = 80, rows: UInt16 = 24, forceRelay: Bool = false, owner: UUID? = nil) async -> Bool {
        await openPtyTicket(hubUrl: hubUrl, targetId: targetId, sessionId: sessionId,
                            cols: cols, rows: rows, forceRelay: forceRelay, owner: owner) != nil
    }

    func openPtyTicket(hubUrl: String, targetId: String, sessionId: String = QlinkBridge.defaultPtySessionId,
                       cols: UInt16 = 80, rows: UInt16 = 24, forceRelay: Bool = false, owner: UUID? = nil) async -> UInt64? {
        guard !Task.isCancelled else { return nil }
        let sessionId = sessionId.isEmpty ? Self.defaultPtySessionId : sessionId
        guard let h = handle else {
            ptyEventFence.invalidate()
            ptyViewIdentity = PtyViewIdentity(targetId: targetId, sessionId: sessionId, owner: owner, requestTicket: 0)
            ptyConnected = false
            ptyPhase = .failed
            ptyOutput = ""
            ptyError = "通信引擎未就绪"
            return nil
        }
        if ptyExpectedId == sessionId && ptyTarget == targetId && ptyViewOwner == owner && (ptyOpenInFlight || ptyConnected) {
            return ptyConnected ? ptyEventFence.requestTicket : nil
        }
        let replacing = ptyExpectedId != nil
        ptyLaunchTicket?.revoke()
        // Retire the old caller before DIAL cancellation; native highwater also prevents
        // a late queued old open from taking over a newer terminal after local revocation.
        if replacing {
            ptyEventFence.invalidate()
            let closingTicket = advancePtyRequestGeneration()
            qlink_client_pty_close_with_ticket(h, closingTicket)
        }
        let generation = advancePtyRequestGeneration()
        ptyEventFence.begin(ticket: generation, sessionId: sessionId)
        ptyViewIdentity = PtyViewIdentity(targetId: targetId, sessionId: sessionId, owner: owner, requestTicket: generation)
        ptyOpenInFlight = true
        let launch = DesktopCallbackTicket.make(self)
        ptyLaunchTicket = launch
        // Always ensure Rust event callback is active before opening standalone PTY
        // (e.g. from Device Detail before/after a remote desktop session).
        registerEventCallback(h)
        ptyConnected = false
        ptyPhase = .opening
        ptyError = nil
        ptyOutput = ""
        let queue = ptyQueue
        let rc: Int32 = await withCheckedContinuation { cont in
            // Wait for previously queued desktop disconnects before standalone PTY attach.
            // Do not block desktop lifecycle on the possibly slow PTY network operation.
            ffiControlQueue.async {
                queue.async {
                    guard DesktopCallbackTicket.lookup(UnsafeMutableRawPointer(bitPattern: launch.id)) != nil else {
                        cont.resume(returning: -6); return
                    }
                    let code: Int32 = hubUrl.withCString { cHub in
                        targetId.withCString { cTarget in
                            sessionId.withCString { cSid in
                                qlink_client_pty_open_with_ticket(h, cHub, cTarget, cSid, cols, rows, forceRelay, generation)
                            }
                        }
                    }
                    cont.resume(returning: code)
                }
            }
        }
        guard ptyRequestGeneration == generation else { return nil }
        if Task.isCancelled {
            closePty(targetId: targetId, sessionId: sessionId, owner: owner, requestTicket: generation)
            return nil
        }
        ptyOpenInFlight = false
        if rc != 0 && ptyPhase != .exited {
            ptyPhase = .failed
        }
        if rc != 0 && ptyError == nil {
            ptyError = "连接远程终端失败 (code=\(rc))"
        }
        return rc == 0 && ptyEventFence.requestTicket == generation ? generation : nil
    }

    func writePty(_ data: String, targetId: String? = nil, sessionId: String? = nil,
                  owner: UUID? = nil, requestTicket: UInt64? = nil) {
        let ticket = ptyEventFence.requestTicket
        guard ptyConnected, ticket != 0, let h = handle,
              ptyCallerMatches(targetId: targetId, sessionId: sessionId, owner: owner, requestTicket: requestTicket) else { return }
        data.withCString { _ = qlink_client_pty_write_with_ticket(h, $0, ticket) }
    }

    func resizePty(cols: UInt16, rows: UInt16, targetId: String? = nil, sessionId: String? = nil,
                   owner: UUID? = nil, requestTicket: UInt64? = nil) {
        let ticket = ptyEventFence.requestTicket
        guard ptyConnected, ticket != 0, let h = handle,
              ptyCallerMatches(targetId: targetId, sessionId: sessionId, owner: owner, requestTicket: requestTicket) else { return }
        _ = qlink_client_pty_resize_with_ticket(h, cols, rows, ticket)
    }

    func closePty(targetId: String? = nil, sessionId: String? = nil, owner: UUID? = nil, requestTicket: UInt64? = nil) {
        guard ptyCallerMatches(targetId: targetId, sessionId: sessionId, owner: owner,
                               requestTicket: requestTicket, requireActiveTicket: false) else { return }
        ptyLaunchTicket?.revoke()
        ptyLaunchTicket = nil
        let closingTicket = advancePtyRequestGeneration()
        ptyEventFence.invalidate()
        ptyViewIdentity = nil
        ptyOpenInFlight = false
        ptyConnected = false
        ptyPhase = .idle
        ptyError = nil
        guard let h = handle else { return }
        // The caller-owned highwater rejects late older opens/closes natively; no
        // repeated queued close is needed (which itself could race a replacement).
        qlink_client_pty_close_with_ticket(h, closingTicket)
    }

    func captureToolsRequestReceipt(ownedBy owner: ToolRequestReceipt? = nil) -> ToolRequestReceipt {
        // An existing window may capture another action, but cannot rebind its owner.
        let scope = owner?.scope ?? toolAccountScope
        return ToolRequestReceipt(scope: scope, nativeGenerationAtCapture: scope.nativeGeneration)
    }

    func isToolsRequestCurrent(_ receipt: ToolRequestReceipt) -> Bool {
        let scope = receipt.scope
        guard scope === toolAccountScope, scope.isActive else { return false }
        if let generation = receipt.nativeGenerationAtCapture { return scope.nativeGeneration == generation }
        return true
    }

    private func awaitToolAccountBarrier(_ receipt: ToolRequestReceipt, handle: OpaquePointer) async throws -> UInt64 {
        // New-login actions captured before the full native logout completes wait on
        // its lifecycle executor. The exact old account receipt is rejected before
        // reading the native generation, not rebound to a newly logged-in identity.
        await withCheckedContinuation { (cont: CheckedContinuation<Void, Never>) in
            ffiControlQueue.async { cont.resume() }
        }
        guard isToolsRequestCurrent(receipt), !Task.isCancelled else { throw CancellationError() }
        let generation = qlink_client_tools_generation(handle)
        guard receipt.scope.bind(generation), isToolsRequestCurrent(receipt) else { throw CancellationError() }
        return generation
    }

    func startPortForward(hubUrl: String, targetId: String, localPort: UInt16, remoteHost: String, remotePort: UInt16, forceRelay: Bool = false, receipt: ToolRequestReceipt) async throws -> PortForwardEntry {
        guard let h = handle else { throw NSError(domain: "Qlink", code: -1, userInfo: [NSLocalizedDescriptionKey: "通信引擎未就绪"]) }
        let scope = receipt.scope
        let toolsGeneration = try await awaitToolAccountBarrier(receipt, handle: h)
        let entry: PortForwardEntry = try await withCheckedThrowingContinuation { cont in
            DispatchQueue.global(qos: .userInitiated).async {
                guard scope.isActive else { cont.resume(throwing: CancellationError()); return }
                var buf = [CChar](repeating: 0, count: 512)
                let rc: Int32 = hubUrl.withCString { cHub in
                    targetId.withCString { cTarget in
                        remoteHost.withCString { cRHost in
                            qlink_client_port_forward_start_for_tools_generation(h, cHub, cTarget, localPort, cRHost, remotePort, forceRelay, &buf, buf.count, toolsGeneration)
                        }
                    }
                }
                guard scope.isActive else { cont.resume(throwing: CancellationError()); return }
                let text = String(cString: buf)
                if rc > 0 {
                    cont.resume(returning: PortForwardEntry(localPort: UInt16(rc), remoteHost: remoteHost, remotePort: remotePort, summary: text, toolsGeneration: toolsGeneration))
                } else {
                    cont.resume(throwing: NSError(domain: "Qlink", code: Int(rc), userInfo: [NSLocalizedDescriptionKey: text.isEmpty ? "端口映射启动失败" : text]))
                }
            }
        }
        guard scope === toolAccountScope, scope.isActive else { throw CancellationError() }
        // A new accepted listener on a reused port supersedes only the old local row.
        portForwards.removeAll { $0.localPort == entry.localPort }
        portForwards.append(entry)
        return entry
    }

    @discardableResult func stopPortForward(_ entry: PortForwardEntry) -> Bool {
        guard let h = handle, let generation = entry.toolsGeneration,
              toolAccountScope.nativeGeneration == generation,
              portForwards.contains(where: { $0.operationID == entry.operationID && $0.toolsGeneration == generation }) else { return false }
        let rc = qlink_client_port_forward_stop_for_tools_generation(h, entry.localPort, generation)
        if rc == 0 || rc == -2 {
            portForwards.removeAll { $0.operationID == entry.operationID && $0.toolsGeneration == generation }
        }
        return rc == 0
    }

    func listRemoteDirPage(
        hubUrl: String,
        targetId: String,
        remotePath: String,
        cursor: UInt32 = 0,
        limit: UInt32 = 500,
        query: String = "",
        forceRelay: Bool = false,
        receipt: ToolRequestReceipt
    ) async throws -> RemoteDirPage {
        guard let h = handle else {
            throw NSError(domain: "Qlink", code: -1, userInfo: [NSLocalizedDescriptionKey: "通信引擎未就绪"])
        }
        let scope = receipt.scope
        let toolsGeneration = try await awaitToolAccountBarrier(receipt, handle: h)
        let result: RemoteDirPage = try await withCheckedThrowingContinuation { cont in
            DispatchQueue.global(qos: .userInitiated).async {
                guard scope.isActive else { cont.resume(throwing: CancellationError()); return }
                let ptr: UnsafeMutablePointer<CChar>? = hubUrl.withCString { cHub in
                    targetId.withCString { cTarget in
                        remotePath.withCString { cPath in
                            query.withCString { cQuery in
                                qlink_client_list_dir_page_for_tools_generation(h, cHub, cTarget, cPath, cursor, limit, cQuery, forceRelay, toolsGeneration)
                            }
                        }
                    }
                }
                guard let ptr else {
                    cont.resume(throwing: NSError(domain: "Qlink", code: -2, userInfo: [NSLocalizedDescriptionKey: "目录读取失败（内存不足）"]))
                    return
                }
                defer { qlink_string_free(ptr) }
                guard scope.isActive else { cont.resume(throwing: CancellationError()); return }
                let text = String(cString: ptr)
                guard let data = text.data(using: .utf8),
                      let parsed = try? JSONDecoder().decode(RemoteDirPage.self, from: data) else {
                    cont.resume(throwing: NSError(domain: "Qlink", code: -5, userInfo: [NSLocalizedDescriptionKey: "目录数据解析失败"]))
                    return
                }
                if parsed.error_kind == "scope_changed" { cont.resume(throwing: CancellationError()); return }
                cont.resume(returning: parsed)
            }
        }
        guard scope === toolAccountScope, scope.isActive else { throw CancellationError() }
        return result
    }

    func listRemoteDir(
        hubUrl: String,
        targetId: String,
        remotePath: String,
        forceRelay: Bool = false,
        receipt: ToolRequestReceipt
    ) async throws -> RemoteDirListing {
        let page = try await listRemoteDirPage(
            hubUrl: hubUrl,
            targetId: targetId,
            remotePath: remotePath,
            cursor: 0,
            limit: 2000,
            query: "",
            forceRelay: forceRelay,
            receipt: receipt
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
        forceRelay: Bool = false,
        receipt: ToolRequestReceipt
    ) async throws -> Int64 {
        guard let h = handle else { throw NSError(domain: "Qlink", code: -1, userInfo: [NSLocalizedDescriptionKey: "通信引擎未就绪"]) }
        let scope = receipt.scope
        let toolsGeneration = try await awaitToolAccountBarrier(receipt, handle: h)
        registerEventCallback(h)
        let result: Int64 = try await withCheckedThrowingContinuation { cont in
            DispatchQueue.global(qos: .userInitiated).async {
                guard scope.isActive else { cont.resume(throwing: CancellationError()); return }
                var err = [CChar](repeating: 0, count: 1024)
                let bytes: Int64 = hubUrl.withCString { cHub in
                    targetId.withCString { cTarget in
                        remotePath.withCString { cRemote in
                            localPath.withCString { cLocal in
                                qlink_client_file_download_for_tools_generation(h, cHub, cTarget, cRemote, cLocal, forceRelay, &err, err.count, toolsGeneration)
                            }
                        }
                    }
                }
                guard scope.isActive else { cont.resume(throwing: CancellationError()); return }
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
        guard scope === toolAccountScope, scope.isActive else { throw CancellationError() }
        return result
    }

    func uploadLocalFile(
        hubUrl: String,
        targetId: String,
        localPath: String,
        remotePath: String,
        forceRelay: Bool = false,
        receipt: ToolRequestReceipt
    ) async throws -> Int64 {
        guard let h = handle else { throw NSError(domain: "Qlink", code: -1, userInfo: [NSLocalizedDescriptionKey: "通信引擎未就绪"]) }
        let scope = receipt.scope
        let toolsGeneration = try await awaitToolAccountBarrier(receipt, handle: h)
        registerEventCallback(h)
        let result: Int64 = try await withCheckedThrowingContinuation { cont in
            DispatchQueue.global(qos: .userInitiated).async {
                guard scope.isActive else { cont.resume(throwing: CancellationError()); return }
                var err = [CChar](repeating: 0, count: 1024)
                let bytes: Int64 = hubUrl.withCString { cHub in
                    targetId.withCString { cTarget in
                        localPath.withCString { cLocal in
                            remotePath.withCString { cRemote in
                                qlink_client_file_upload_for_tools_generation(h, cHub, cTarget, cLocal, cRemote, forceRelay, &err, err.count, toolsGeneration)
                            }
                        }
                    }
                }
                guard scope.isActive else { cont.resume(throwing: CancellationError()); return }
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
        guard scope === toolAccountScope, scope.isActive else { throw CancellationError() }
        return result
    }

    @discardableResult func pauseFileTransfer(_ progress: FileTransferProgress) -> Bool {
        guard let h = handle, let generation = progress.toolsGeneration,
              toolAccountScope.nativeGeneration == generation,
              progress.state == "running", let active = activeFileTransfer,
              active.state == "running", active.toolsGeneration == generation,
              active.direction == progress.direction, active.localPath == progress.localPath,
              active.remotePath == progress.remotePath else { return false }
        return qlink_client_file_pause_for_tools_generation(h, generation) == 0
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

    func disconnect() { disconnectDesktop(closeAllTools: false) }

    func disconnectAll() { disconnectDesktop(closeAllTools: true) }

    private func disconnectDesktop(closeAllTools: Bool) {
        setConnectionAttemptActive(false)
        setMicCaptureEnabled(false, deactivateOnStop: true, notifyIfActive: true)
        desktopTicket?.revoke()
        desktopTicket = nil
        desktopEventFence = DesktopEventFence()
        desktopDeferredStatus.removeAll(keepingCapacity: true)
        isVideoPaused = false
        resetRendererRate()
        statusText = "连接已断开"
        pendingConnectRequest = nil
        DevTelemetry.log(level: "INFO", domain: "ffi.session", action: "disconnect", outcome: "ok", phase: "DISCONNECTING")
        audioEngine.resetForNewSession()
        videoController.resetForNewSession()
        isConnected = false
        hasFirstVideoFrame = false
        clearDesktopHostStatus()
        lastTelemetryAt = .distantPast
        lastTelemetryExAt = .distantPast
        authChallengeRequired = false
        authRejectedMessage = nil
        if closeAllTools {
            // Full account/exit cleanup invalidates pending native launches and all old
            // local event/operation scopes. Normal desktop navigation leaves these alone.
            toolAccountScope.revoke()
            toolAccountScope = ToolAccountScope()
            closePty()
            ptyOutput = ""
            activeFileTransfer = nil
            portForwards.removeAll(keepingCapacity: true)
            eventTicket?.revoke()
            eventTicket = nil
            pendingAssistCode = nil
            if let h = handle { qlink_client_set_assist_code(h, nil) }
            disableFileHost()
        }
        if let h = handle {
            let nextScope = toolAccountScope
            ffiControlQueue.async {
                if closeAllTools {
                    qlink_client_disconnect(h)
                    // This next account can acquire only the post-logout native generation.
                    nextScope.bind(qlink_client_tools_generation(h))
                } else {
                    // Preserve independently owned PTY, file and forwarding sessions.
                    qlink_client_disconnect_desktop(h)
                }
            }
        }
    }

    deinit {
        for observer in lifecycleObservers {
            NotificationCenter.default.removeObserver(observer)
        }
        // Stop accepting the original native mic generation before losing its handle.
        micCaptureReceipt?.revoke()
        desktopTicket?.revoke()
        eventTicket?.revoke()
        ptyLaunchTicket?.revoke()
        toolAccountScope.revoke()
        pathMonitor.cancel()
        mediaCallbacks.rawHandle = nil
        if let h = handle {
            ffiControlQueue.sync {}
            ptyQueue.sync {}
            ffiControlQueue.sync {
                qlink_client_set_event_callback(h, nil, nil)
                qlink_client_destroy(h)
            }
        }
    }
}
