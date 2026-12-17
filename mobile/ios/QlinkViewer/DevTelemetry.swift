import AVFoundation
import Foundation
import Network
import QlinkCore
#if os(iOS)
import UIKit
#elseif os(macOS)
import AppKit
#endif

enum DevTelemetry {
    #if QLINK_DEV_CHANNEL
    static let isDevChannel: Bool = true
    #else
    static let isDevChannel: Bool = false
    #endif

    private static let lock = NSLock()
    private static var started = false
    private static var pathMonitor: NWPathMonitor?
    private static var _httpSession: URLSession = .shared

    static var httpSession: URLSession {
        get {
            lock.lock()
            defer { lock.unlock() }
            return _httpSession
        }
        set {
            lock.lock()
            _httpSession = newValue
            lock.unlock()
        }
    }

    static func start() {
        lock.lock()
        if started {
            lock.unlock()
            return
        }
        started = true
        lock.unlock()

        let baseDir = FileManager.default.urls(for: .cachesDirectory, in: .userDomainMask).first
            ?? FileManager.default.temporaryDirectory
        let logDir = baseDir.appendingPathComponent("dev-logs", isDirectory: true)
        try? FileManager.default.createDirectory(at: logDir, withIntermediateDirectories: true)

        #if os(macOS)
        let platName = "macos"
        let osStr = "macOS \(ProcessInfo.processInfo.operatingSystemVersionString)"
        let modelStr = Host.current().localizedName ?? "Mac"
        #else
        let platName = "ios"
        let osStr = "iOS \(UIDevice.current.systemVersion)"
        let modelStr = UIDevice.current.model
        #endif
        logDir.path.withCString { cDir in
            platName.withCString { cPlat in
                _ = qlink_client_init_dev_log(nil, cDir, cPlat, isDevChannel)
            }
        }

        let ver = ((Bundle.main.infoDictionary?["QlinkFullVersion"] as? String)?.trimmingCharacters(in: .whitespacesAndNewlines))
            .flatMap { $0.isEmpty ? nil : $0 }
            ?? (Bundle.main.infoDictionary?["CFBundleShortVersionString"] as? String)
            ?? "2.0.0"
        log(
            level: "INFO",
            domain: "app.lifecycle",
            action: "boot",
            outcome: "ok",
            data: [
                "channel": isDevChannel ? "dev" : "prod",
                "version": ver,
                "os": osStr,
                "model": modelStr,
            ]
        )

        guard isDevChannel else { return }

        // Observe iOS network interface transitions (Wi-Fi <-> 5G / VPN / lost), deduplicated!
        let monitor = NWPathMonitor()
        let bootUptime = ProcessInfo.processInfo.systemUptime
        var lastPathSig = ""
        monitor.pathUpdateHandler = { path in
            let kind: String
            if path.usesInterfaceType(.wifi) { kind = "wifi" }
            else if path.usesInterfaceType(.cellular) { kind = "cellular" }
            else if path.usesInterfaceType(.wiredEthernet) { kind = "ethernet" }
            else { kind = "other" }
            let satisfied = (path.status == .satisfied)
            // Ignore transient cold-boot unsettled unsatisfied path in first 1.5s
            if !satisfied && (ProcessInfo.processInfo.systemUptime - bootUptime) < 1.5 {
                return
            }
            let sig = "\(satisfied)|\(kind)|\(path.isExpensive)|\(path.isConstrained)"
            if sig == lastPathSig { return }
            lastPathSig = sig
            log(
                level: satisfied ? "INFO" : "WARN",
                domain: "net.os",
                action: satisfied ? "path_satisfied" : "path_unsatisfied",
                outcome: satisfied ? "ok" : "err",
                data: ["kind": kind, "expensive": path.isExpensive, "constrained": path.isConstrained]
            )
        }
        monitor.start(queue: DispatchQueue(label: "io.qlink.ios.dev.netmon", qos: .utility))
        pathMonitor = monitor

        NotificationCenter.default.addObserver(
            forName: ProcessInfo.thermalStateDidChangeNotification,
            object: nil,
            queue: .main
        ) { _ in
            let state = ProcessInfo.processInfo.thermalState.rawValue
            log(
                level: state >= 2 ? "WARN" : "INFO",
                domain: "device.thermal",
                action: "thermal_change",
                outcome: "ok",
                data: ["thermal_level": state]
            )
        }

        #if os(iOS)
        NotificationCenter.default.addObserver(
            forName: AVAudioSession.interruptionNotification,
            object: nil,
            queue: .main
        ) { note in
            let kind = (note.userInfo?[AVAudioSessionInterruptionTypeKey] as? UInt) ?? 0
            log(
                level: "WARN",
                domain: "audio.os",
                action: "av_interruption",
                outcome: "ok",
                data: ["type": kind]
            )
        }
        #endif
    }

    static func log(
        level: String,
        domain: String,
        action: String,
        outcome: String,
        durationMs: UInt64 = 0,
        phase: String = "IDLE",
        traceId: String = "",
        data: [String: Any]? = nil
    ) {
        if !isDevChannel && level != "ERROR" { return }
        var jsonStr = ""
        if let data, !data.isEmpty,
           let raw = try? JSONSerialization.data(withJSONObject: data),
           let s = String(data: raw, encoding: .utf8) {
            jsonStr = String(s.prefix(3500))
        }
        level.withCString { cLvl in
            phase.withCString { cPhase in
                domain.withCString { cDom in
                    action.withCString { cAct in
                        outcome.withCString { cOut in
                            traceId.withCString { cTr in
                                jsonStr.withCString { cData in
                                    _ = qlink_client_log_event(nil, cLvl, cPhase, cDom, cAct, cOut, durationMs, cTr, cData)
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    static func logUi(_ action: String, detail: String = "") {
        guard isDevChannel else { return }
        log(level: "INFO", domain: "ui.action", action: action, outcome: "ok", data: detail.isEmpty ? nil : ["detail": detail])
    }

    static func logApi(method: String, path: String, status: Int, durationMs: UInt64, error: String? = nil) {
        if !isDevChannel && error == nil { return }
        let pathOnly = path.split(separator: "?").first.map(String.init) ?? path
        let level: String = error != nil ? (status >= 500 || status <= 0 ? "ERROR" : "WARN") : "INFO"
        var payload: [String: Any] = ["status": status]
        if let error, !error.isEmpty {
            payload["error"] = String(error.prefix(300))
        }
        log(
            level: level,
            domain: "http.api",
            action: "\(method) \(pathOnly)",
            outcome: error == nil ? "ok" : "err",
            durationMs: durationMs,
            data: payload
        )
    }

    @discardableResult
    static func markAnomaly(_ note: String = "") -> UInt64 {
        note.withCString { qlink_client_mark_anomaly(nil, $0) }
    }

    static func poll(sinceSeq: UInt64) -> String {
        var buf = [CChar](repeating: 0, count: 256 * 1024)
        let n = qlink_client_poll_diag_events(nil, sinceSeq, &buf, buf.count)
        return n > 0 ? String(cString: buf) : "{}"
    }

    static func clear() {
        qlink_client_clear_diag_events(nil)
    }

    static func exportZipURL(sliceOnly: Bool) throws -> URL {
        let baseDir = FileManager.default.urls(for: .cachesDirectory, in: .userDomainMask).first
            ?? FileManager.default.temporaryDirectory
        let dir = baseDir.appendingPathComponent("diag", isDirectory: true)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        let tag = sliceOnly ? "slice" : "full"
        let ch = isDevChannel ? "dev" : "prod"
        let fileURL = dir.appendingPathComponent("qlink-\(ch)-\(tag)-\(Int(Date().timeIntervalSince1970)).qlink-diag.zip")
        let rc = fileURL.path.withCString { qlink_client_export_diagnostics(nil, $0, sliceOnly) }
        guard rc > 0, FileManager.default.fileExists(atPath: fileURL.path) else {
            throw NSError(domain: "QlinkDiag", code: Int(rc), userInfo: [NSLocalizedDescriptionKey: "导出诊断压缩包失败 (rc=\(rc))"])
        }
        return fileURL
    }

    @MainActor
    static func presentShareSheet(for fileURL: URL) {
        #if os(iOS)
        let vc = UIActivityViewController(activityItems: [fileURL], applicationActivities: nil)
        guard let scene = UIApplication.shared.connectedScenes.first as? UIWindowScene,
              let root = scene.keyWindow?.rootViewController else { return }
        var top = root
        while let presented = top.presentedViewController {
            top = presented
        }
        vc.popoverPresentationController?.sourceView = top.view
        vc.popoverPresentationController?.sourceRect = CGRect(x: top.view.bounds.midX, y: top.view.bounds.midY, width: 1, height: 1)
        top.present(vc, animated: true)
        #elseif os(macOS)
        NSWorkspace.shared.activateFileViewerSelecting([fileURL])
        #endif
    }

    static func uploadZipToHub(
        hubHttp: String,
        token: String,
        deviceId: String,
        sessionId: String,
        sliceOnly: Bool
    ) async throws -> String {
        guard !token.isEmpty else {
            throw NSError(domain: "QlinkDiag", code: -1, userInfo: [NSLocalizedDescriptionKey: "请先登录账号后再上传诊断包"])
        }
        let zipURL = try exportZipURL(sliceOnly: sliceOnly)
        defer { try? FileManager.default.removeItem(at: zipURL) }
        let bytes = try Data(contentsOf: zipURL)
        let base = HubAccountClient.normalizeHttp(hubHttp)
        guard let url = URL(string: "\(base)/api/dev/diag-upload") else {
            throw NSError(domain: "QlinkDiag", code: -2, userInfo: [NSLocalizedDescriptionKey: "服务器地址无效"])
        }
        var req = URLRequest(url: url, timeoutInterval: 30)
        req.httpMethod = "POST"
        req.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
        req.setValue("application/zip", forHTTPHeaderField: "Content-Type")
        #if os(macOS)
        req.setValue("macos", forHTTPHeaderField: "X-Qlink-Platform")
        #else
        req.setValue("ios", forHTTPHeaderField: "X-Qlink-Platform")
        #endif
        req.setValue(deviceId.isEmpty ? "nodev" : deviceId, forHTTPHeaderField: "X-Qlink-Device-Id")
        req.setValue(sessionId.isEmpty ? "idle" : sessionId, forHTTPHeaderField: "X-Qlink-Session-Id")
        req.setValue(sliceOnly ? "1" : "0", forHTTPHeaderField: "X-Qlink-Slice")
        req.httpBody = bytes

        let (respData, resp) = try await httpSession.data(for: req)
        let status = (resp as? HTTPURLResponse)?.statusCode ?? 500
        let obj = (try? JSONSerialization.jsonObject(with: respData)) as? [String: Any]
        guard (200...299).contains(status) else {
            let msg = (obj?["error"] as? String) ?? "上传失败 (HTTP \(status))"
            throw NSError(domain: "QlinkDiag", code: status, userInfo: [NSLocalizedDescriptionKey: msg])
        }
        let id = (obj?["id"] as? String) ?? "ok"
        let kb = Double(bytes.count) / 1024.0
        return String(format: "已上传 %.1f KB · ID: %@", kb, id)
    }
}
