import CryptoKit
import Foundation
import UIKit

struct UpdatePlatformAsset: Codable, Equatable {
    let url: String?
    let sha256: String?
    let size: Int64?
    let altstore_source_url: String?
}

struct UpdateManifest: Codable, Equatable, Identifiable {
    let version: String
    let notes: String?
    let mandatory: Bool?
    let ios: UpdatePlatformAsset?

    var id: String { version }
    var isMandatory: Bool { mandatory ?? false }
    var displayNotes: String {
        let trimmed = (notes ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
        return trimmed.isEmpty ? "性能优化与体验升级" : trimmed
    }
}

enum AppVersionComparator {
    static func parseParts(_ raw: String) -> [Int] {
        var cleaned = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        if cleaned.hasPrefix("v") || cleaned.hasPrefix("V") {
            cleaned.removeFirst()
        }
        if let dash = cleaned.firstIndex(of: "-") {
            cleaned = String(cleaned[..<dash])
        }
        if let plus = cleaned.firstIndex(of: "+") {
            cleaned = String(cleaned[..<plus])
        }
        guard !cleaned.isEmpty else { return [0] }
        return cleaned.split(separator: ".").map { segment in
            let digits = segment.prefix { $0.isNumber }
            return Int(digits) ?? 0
        }
    }

    static func compare(_ a: String, _ b: String, isDevChannel: Bool = DevTelemetry.isDevChannel) -> Int {
        let pa = parseParts(a)
        let pb = parseParts(b)
        let count = max(pa.count, pb.count)
        for i in 0..<count {
            let va = i < pa.count ? pa[i] : 0
            let vb = i < pb.count ? pb[i] : 0
            if va != vb { return va < vb ? -1 : 1 }
        }
        // Pre-release tie-breaker:
        // - SemVer: release (no "-") > pre-release (has "-").
        // - Legacy iOS Dev builds store numeric `CFBundleShortVersionString` (e.g. "2.1.1") without "-dev",
        //   while `/api/update/dev` returns "2.1.1-dev". On dev channel, treat bare "X.Y.Z" as preNum=1
        //   (equivalent to "X.Y.Z-dev") so installing "2.1.1-dev" NEVER loops prompting to re-install "2.1.1-dev",
        //   while "2.1.1-dev2" (preNum=2) still cleanly triggers an update!
        let preRank: (String) -> (isRelease: Bool, num: Int) = { raw in
            let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
            guard let dash = trimmed.firstIndex(of: "-") else {
                return isDevChannel ? (false, 1) : (true, Int.max)
            }
            let tail = trimmed[trimmed.index(after: dash)...]
            let digits = tail.filter { $0.isNumber }
            return (false, Int(digits) ?? 1)
        }
        let ra = preRank(a)
        let rb = preRank(b)
        if ra.isRelease != rb.isRelease { return ra.isRelease ? 1 : -1 }
        if ra.num != rb.num { return ra.num < rb.num ? -1 : 1 }
        return 0
    }

    static func isNewer(_ latest: String, than current: String) -> Bool {
        let trimmed = latest.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return false }
        return compare(trimmed, current, isDevChannel: DevTelemetry.isDevChannel) > 0
    }
}

enum IPADownloadPhase: Equatable {
    case idle
    case downloading(downloaded: Int64, total: Int64)
    case verifying
    case ready(URL)
    case failed(String)

    var isBusy: Bool {
        switch self {
        case .downloading, .verifying:
            return true
        default:
            return false
        }
    }
}

private final class IPADownloadDelegate: NSObject, URLSessionDownloadDelegate {
    private let onProgress: (Int64, Int64) -> Void
    private let onComplete: (Result<URL, Error>) -> Void
    private var finished = false
    private let lock = NSLock()

    init(
        onProgress: @escaping (Int64, Int64) -> Void,
        onComplete: @escaping (Result<URL, Error>) -> Void
    ) {
        self.onProgress = onProgress
        self.onComplete = onComplete
    }

    private func finishOnce(_ result: Result<URL, Error>) {
        lock.lock()
        defer { lock.unlock() }
        guard !finished else { return }
        finished = true
        onComplete(result)
    }

    func urlSession(
        _ session: URLSession,
        downloadTask: URLSessionDownloadTask,
        didWriteData bytesWritten: Int64,
        totalBytesWritten: Int64,
        totalBytesExpectedToWrite: Int64
    ) {
        onProgress(totalBytesWritten, totalBytesExpectedToWrite)
    }

    func urlSession(
        _ session: URLSession,
        downloadTask: URLSessionDownloadTask,
        didFinishDownloadingTo location: URL
    ) {
        if let http = downloadTask.response as? HTTPURLResponse, !(200...299).contains(http.statusCode) {
            finishOnce(.failure(NSError(
                domain: "QlinkUpdater",
                code: http.statusCode,
                userInfo: [NSLocalizedDescriptionKey: "下载 IPA 失败 (HTTP \(http.statusCode))"]
            )))
            return
        }
        // Move immediately out of URLSession's ephemeral temp location before this callback returns.
        let fm = FileManager.default
        let tempCopy = fm.temporaryDirectory.appendingPathComponent("qlink-dl-\(UUID().uuidString).ipa.part")
        do {
            if fm.fileExists(atPath: tempCopy.path) {
                try fm.removeItem(at: tempCopy)
            }
            try fm.moveItem(at: location, to: tempCopy)
            finishOnce(.success(tempCopy))
        } catch {
            finishOnce(.failure(error))
        }
    }

    func urlSession(_ session: URLSession, task: URLSessionTask, didCompleteWithError error: Error?) {
        if let error {
            finishOnce(.failure(error))
        }
    }
}

@MainActor
final class AppUpdateManager: ObservableObject {
    @Published var checking = false
    @Published var pendingManifest: UpdateManifest? = nil
    @Published var showUpdateSheet = false
    @Published var downloadPhase: IPADownloadPhase = .idle
    @Published var shareFileURL: URL? = nil

    private var activeHubHttp: String = HubAccountClient.defaultHubHttp
    private var activeDownloadTask: URLSessionDownloadTask? = nil
    private var activeSession: URLSession? = nil
    private var dismissedVersionInSession: String = ""

    private let skippedVersionKey = "qlink_v2_skipped_update_version"

    var currentVersion: String {
        if let full = (Bundle.main.infoDictionary?["QlinkFullVersion"] as? String)?
            .trimmingCharacters(in: .whitespacesAndNewlines),
           !full.isEmpty {
            return full
        }
        let v = (Bundle.main.infoDictionary?["CFBundleShortVersionString"] as? String ?? "")
            .trimmingCharacters(in: .whitespacesAndNewlines)
        return v.isEmpty ? "2.0.0" : v
    }

    func resolvedIpaURL(for manifest: UpdateManifest? = nil, hubHttp: String? = nil) -> URL? {
        let base = HubAccountClient.normalizeHttp(hubHttp ?? activeHubHttp)
        let m = manifest ?? pendingManifest
        let raw = (m?.ios?.url ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
        if raw.hasPrefix("http://") || raw.hasPrefix("https://") {
            return URL(string: raw)
        }
        if raw.hasPrefix("/") {
            return URL(string: base + raw)
        }
        if !raw.isEmpty {
            return URL(string: "\(base)/\(raw)")
        }
        let ver = m?.version ?? currentVersion
        return URL(string: "https://github.com/Bireo/Qlink/releases/download/v\(ver)/Qlink-iOS-\(ver).ipa")
    }

    func resolvedAltStoreSourceURLString(for manifest: UpdateManifest? = nil, hubHttp: String? = nil) -> String {
        let base = HubAccountClient.normalizeHttp(hubHttp ?? activeHubHttp)
        let raw = (manifest?.ios?.altstore_source_url ?? pendingManifest?.ios?.altstore_source_url ?? "")
            .trimmingCharacters(in: .whitespacesAndNewlines)
        if raw.hasPrefix("http://") || raw.hasPrefix("https://") {
            return raw
        }
        if raw.hasPrefix("/") {
            return base + raw
        }
        return "\(base)/api/update/altstore-source.json"
    }

    func checkForUpdate(
        hubHttp: String,
        manual: Bool,
        onToast: ((String) -> Void)? = nil
    ) async {
        guard !checking else { return }
        activeHubHttp = HubAccountClient.normalizeHttp(hubHttp)
        checking = true
        defer { checking = false }

        do {
            let manifest = try await fetchLatestManifest(hubHttp: activeHubHttp)
            let latest = manifest.version.trimmingCharacters(in: .whitespacesAndNewlines)
            if AppVersionComparator.isNewer(latest, than: currentVersion) {
                if !manual && !manifest.isMandatory {
                    let skipped = UserDefaults.standard.string(forKey: skippedVersionKey)?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
                    if skipped == latest || dismissedVersionInSession == latest {
                        return
                    }
                }
                if pendingManifest?.version != manifest.version {
                    downloadPhase = .idle
                }
                pendingManifest = manifest
                showUpdateSheet = true
            } else if manual {
                onToast?("当前已是最新版本 v\(currentVersion)")
            }
        } catch {
            if manual {
                onToast?(error.localizedDescription.isEmpty ? "检查更新失败，请稍后重试" : error.localizedDescription)
            }
        }
    }

    func dismissForSession() {
        guard let m = pendingManifest, !m.isMandatory else { return }
        dismissedVersionInSession = m.version
        showUpdateSheet = false
    }

    func skipVersion(_ version: String, onToast: ((String) -> Void)? = nil) {
        UserDefaults.standard.set(version, forKey: skippedVersionKey)
        dismissedVersionInSession = version
        showUpdateSheet = false
        onToast?("已忽略 v\(version)，可在「关于」页随时手动检查更新")
    }

    func cancelDownload() {
        activeDownloadTask?.cancel()
        activeDownloadTask = nil
        activeSession?.invalidateAndCancel()
        activeSession = nil
        downloadPhase = .idle
    }

    func downloadAndPrepareIpa() {
        guard let manifest = pendingManifest else { return }
        guard let downloadURL = resolvedIpaURL(for: manifest) else {
            downloadPhase = .failed("未配置有效的 iOS IPA 下载地址")
            return
        }

        let safeVer = manifest.version.replacingOccurrences(
            of: "[^0-9A-Za-z._-]",
            with: "_",
            options: .regularExpression
        )
        let cacheDir = Self.updatesDirectory()
        let finalFile = cacheDir.appendingPathComponent("Qlink-iOS-\(safeVer).ipa")
        let expectedSha = (manifest.ios?.sha256 ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
        let declaredSize = max(0, manifest.ios?.size ?? 0)

        // Reuse cached IPA when SHA-256 matches
        if !expectedSha.isEmpty, FileManager.default.fileExists(atPath: finalFile.path) {
            downloadPhase = .verifying
            Task.detached(priority: .userInitiated) { [weak self] in
                let actual = Self.computeSha256Hex(fileURL: finalFile)
                await MainActor.run {
                    guard let self else { return }
                    if let actual, actual.caseInsensitiveCompare(expectedSha) == .orderedSame {
                        self.downloadPhase = .ready(finalFile)
                        self.shareFileURL = finalFile
                    } else {
                        try? FileManager.default.removeItem(at: finalFile)
                        self.startFreshDownload(
                            url: downloadURL,
                            finalFile: finalFile,
                            expectedSha: expectedSha,
                            declaredSize: declaredSize,
                            safeVer: safeVer
                        )
                    }
                }
            }
            return
        }

        startFreshDownload(
            url: downloadURL,
            finalFile: finalFile,
            expectedSha: expectedSha,
            declaredSize: declaredSize,
            safeVer: safeVer
        )
    }

    private func startFreshDownload(
        url: URL,
        finalFile: URL,
        expectedSha: String,
        declaredSize: Int64,
        safeVer: String
    ) {
        cancelDownload()
        Self.cleanOldCachedIpas(keepingPrefix: "Qlink-iOS-\(safeVer)")
        downloadPhase = .downloading(downloaded: 0, total: declaredSize)

        let delegate = IPADownloadDelegate(
            onProgress: { [weak self] downloaded, expected in
                let total = expected > 0 ? expected : declaredSize
                Task { @MainActor [weak self] in
                    guard let self else { return }
                    if case .downloading = self.downloadPhase {
                        self.downloadPhase = .downloading(downloaded: downloaded, total: total)
                    }
                }
            },
            onComplete: { [weak self] result in
                Task { @MainActor [weak self] in
                    guard let self else { return }
                    self.activeDownloadTask = nil
                    self.activeSession?.finishTasksAndInvalidate()
                    self.activeSession = nil

                    switch result {
                    case .failure(let err):
                        let nsErr = err as NSError
                        if nsErr.domain == NSURLErrorDomain && nsErr.code == NSURLErrorCancelled {
                            self.downloadPhase = .idle
                        } else {
                            self.downloadPhase = .failed(err.localizedDescription)
                        }
                    case .success(let partFile):
                        self.verifyAndFinalize(partFile: partFile, finalFile: finalFile, expectedSha: expectedSha)
                    }
                }
            }
        )

        let config = URLSessionConfiguration.ephemeral
        config.timeoutIntervalForRequest = 30
        config.timeoutIntervalForResource = 600
        let session = URLSession(configuration: config, delegate: delegate, delegateQueue: nil)
        var req = URLRequest(url: url)
        req.setValue("Qlink-iOS-Updater", forHTTPHeaderField: "User-Agent")
        let task = session.downloadTask(with: req)
        activeSession = session
        activeDownloadTask = task
        task.resume()
    }

    private func verifyAndFinalize(partFile: URL, finalFile: URL, expectedSha: String) {
        downloadPhase = .verifying
        Task.detached(priority: .userInitiated) { [weak self] in
            let fm = FileManager.default
            defer {
                if fm.fileExists(atPath: partFile.path) {
                    try? fm.removeItem(at: partFile)
                }
            }
            let attrs = try? fm.attributesOfItem(atPath: partFile.path)
            let fileSize = (attrs?[.size] as? NSNumber)?.int64Value ?? 0
            guard fileSize > 0 else {
                await MainActor.run {
                    self?.downloadPhase = .failed("下载的 IPA 文件为空，请重试")
                }
                return
            }
            if !expectedSha.isEmpty {
                guard let actualSha = Self.computeSha256Hex(fileURL: partFile),
                      actualSha.caseInsensitiveCompare(expectedSha) == .orderedSame else {
                    await MainActor.run {
                        self?.downloadPhase = .failed("IPA 完整性校验失败（SHA-256 不匹配），请重试下载")
                    }
                    return
                }
            }
            do {
                if fm.fileExists(atPath: finalFile.path) {
                    try fm.removeItem(at: finalFile)
                }
                try fm.moveItem(at: partFile, to: finalFile)
                await MainActor.run {
                    guard let self else { return }
                    self.downloadPhase = .ready(finalFile)
                    self.shareFileURL = finalFile
                }
            } catch {
                await MainActor.run {
                    self?.downloadPhase = .failed("保存 IPA 文件失败：\(error.localizedDescription)")
                }
            }
        }
    }

    func openInSignerStore(scheme: String, hubHttp: String? = nil, onToast: @escaping (String) -> Void) {
        let sourceURL = resolvedAltStoreSourceURLString(hubHttp: hubHttp)
        let encoded = sourceURL.addingPercentEncoding(withAllowedCharacters: .urlQueryAllowed) ?? sourceURL
        if let deepLink = URL(string: "\(scheme)://source?url=\(encoded)"),
           UIApplication.shared.canOpenURL(deepLink) {
            UIApplication.shared.open(deepLink)
            return
        }
        UIPasteboard.general.string = sourceURL
        let label = scheme == "sidestore" ? "SideStore" : "AltStore"
        onToast("未检测到 \(label)，已复制更新源地址，可直接粘贴到自签工具")
    }

    func copyAltStoreSource(hubHttp: String? = nil, onToast: @escaping (String) -> Void) {
        let sourceURL = resolvedAltStoreSourceURLString(hubHttp: hubHttp)
        UIPasteboard.general.string = sourceURL
        onToast("已复制 AltStore / SideStore 自动更新源地址")
    }

    func openIpaInSafari(hubHttp: String? = nil, onToast: @escaping (String) -> Void) {
        guard let url = resolvedIpaURL(hubHttp: hubHttp) else {
            onToast("未配置有效的 IPA 下载链接")
            return
        }
        UIApplication.shared.open(url)
    }

    private func fetchLatestManifest(hubHttp: String) async throws -> UpdateManifest {
        let base = HubAccountClient.normalizeHttp(hubHttp)
        let endpoint = DevTelemetry.isDevChannel ? "/api/update/dev" : "/api/update/latest"
        // Production OTA pulls directly from GitHub Releases -> Cloudflare edge -> Hub lightweight JSON,
        // avoiding heavy installer/manifest egress on Aliyun ECS.
        let candidates: [String] = DevTelemetry.isDevChannel
            ? ["\(base)\(endpoint)"]
            : [
                "https://github.com/Bireo/Qlink/releases/latest/download/update-manifest.json",
                "https://typeflow.l.cd/api/qlink/update/latest",
                "\(base)\(endpoint)",
            ]
        for candidate in candidates {
            if let url = URL(string: candidate) {
                var req = URLRequest(url: url, timeoutInterval: 12)
                req.cachePolicy = .reloadIgnoringLocalCacheData
                req.setValue("application/json", forHTTPHeaderField: "Accept")
                if let (data, resp) = try? await URLSession.shared.data(for: req),
                   let http = resp as? HTTPURLResponse,
                   (200...299).contains(http.statusCode),
                   let decoded = try? JSONDecoder().decode(UpdateManifest.self, from: data),
                   !decoded.version.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                    return decoded
                }
            }
        }
        if DevTelemetry.isDevChannel {
            return UpdateManifest(version: "", notes: "当前无 Dev 通道新版本", mandatory: false, ios: nil)
        }

        // Fallback to /health -> latest_client_version (download from GitHub Releases)
        guard let healthURL = URL(string: "\(base)/health") else {
            throw NSError(domain: "QlinkUpdater", code: -1, userInfo: [NSLocalizedDescriptionKey: "服务器地址无效"])
        }
        var hReq = URLRequest(url: healthURL, timeoutInterval: 10)
        hReq.cachePolicy = .reloadIgnoringLocalCacheData
        let (data, resp) = try await URLSession.shared.data(for: hReq)
        guard let http = resp as? HTTPURLResponse, (200...299).contains(http.statusCode) else {
            throw NSError(domain: "QlinkUpdater", code: -2, userInfo: [NSLocalizedDescriptionKey: "无法连接更新服务器"])
        }
        struct HealthVer: Decodable { let latest_client_version: String? }
        let hv = try JSONDecoder().decode(HealthVer.self, from: data)
        let ver = (hv.latest_client_version ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
        guard !ver.isEmpty else {
            throw NSError(domain: "QlinkUpdater", code: -3, userInfo: [NSLocalizedDescriptionKey: "服务器未返回有效版本号"])
        }
        return UpdateManifest(
            version: ver,
            notes: "性能优化与稳定性提升",
            mandatory: false,
            ios: UpdatePlatformAsset(
                url: "https://github.com/Bireo/Qlink/releases/download/v\(ver)/Qlink-iOS-\(ver).ipa",
                sha256: "",
                size: 0,
                altstore_source_url: "\(base)/api/update/altstore-source.json"
            )
        )
    }

    nonisolated static func formatByteSize(_ bytes: Int64) -> String {
        guard bytes > 0 else { return "0 B" }
        let kb = 1024.0
        let mb = kb * 1024.0
        if Double(bytes) >= mb {
            return String(format: "%.1f MB", Double(bytes) / mb)
        }
        if Double(bytes) >= kb {
            return String(format: "%.0f KB", Double(bytes) / kb)
        }
        return "\(bytes) B"
    }

    nonisolated private static func updatesDirectory() -> URL {
        let base = FileManager.default.urls(for: .cachesDirectory, in: .userDomainMask).first
            ?? FileManager.default.temporaryDirectory
        let dir = base.appendingPathComponent("QlinkUpdates", isDirectory: true)
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        return dir
    }

    nonisolated private static func cleanOldCachedIpas(keepingPrefix: String) {
        let dir = updatesDirectory()
        guard let items = try? FileManager.default.contentsOfDirectory(at: dir, includingPropertiesForKeys: nil) else {
            return
        }
        for item in items where !item.lastPathComponent.hasPrefix(keepingPrefix) {
            try? FileManager.default.removeItem(at: item)
        }
    }

    nonisolated private static func computeSha256Hex(fileURL: URL) -> String? {
        guard let handle = try? FileHandle(forReadingFrom: fileURL) else { return nil }
        defer { try? handle.close() }
        var hasher = SHA256()
        while true {
            let chunk = autoreleasepool { try? handle.read(upToCount: 64 * 1024) }
            guard let data = chunk, !data.isEmpty else { break }
            hasher.update(data: data)
        }
        return hasher.finalize().map { String(format: "%02x", $0) }.joined()
    }
}
