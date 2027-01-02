#if os(macOS)
import AppKit
import CryptoKit
import Foundation
import SwiftUI

// Existing release-root Ed25519 metadata format; a signed app bundle must
// provision this public key. Missing/unsupported trust stays manual-only.
private enum MacReleaseTrust {
    static let manual = "更新未通过可信发布校验，已保留当前版本和数据。请从 GitHub 官方 Releases 人工核验。"
    static let minBytes: Int64 = 100_000
    static let maxBytes: Int64 = 8 * 1024 * 1024 * 1024
    struct Version {
        let core: [UInt32]
        let rank: UInt64
        let dev: Bool
        let normalized: String
    }
    struct Proof: Sendable {
        let version: String
        let fileName: String
        let url: URL
        let sha256: String
        let size: Int64
    }
    static func parse(_ input: String) -> Version? {
        var raw = input.trimmingCharacters(in: .whitespacesAndNewlines)
        if raw.first == "v" || raw.first == "V" { raw.removeFirst() }
        let parts = raw.split(separator: "-", omittingEmptySubsequences: false)
        guard parts.count == 1 || parts.count == 2 else { return nil }
        func number(_ s: Substring) -> UInt32? {
            guard !s.isEmpty, s.count <= 9, !(s.count > 1 && s.first == "0"),
                  s.utf8.allSatisfy({ $0 >= 48 && $0 <= 57 }) else { return nil }
            return UInt32(s)
        }
        let components = parts[0].split(separator: ".", omittingEmptySubsequences: false)
        guard components.count == 3 else { return nil }
        let core = components.compactMap { number($0) }
        guard core.count == 3 else { return nil }
        if parts.count == 1 { return Version(core: core, rank: UInt64.max, dev: false, normalized: raw) }
        let pre = parts[1]
        guard pre.hasPrefix("dev") else { return nil }
        let tail = pre.dropFirst(3)
        if tail.isEmpty { return Version(core: core, rank: 0, dev: true, normalized: raw) }
        guard let n = number(tail), n > 0 else { return nil }
        return Version(core: core, rank: UInt64(n), dev: true, normalized: raw)
    }
    static func compare(_ a: Version, _ b: Version) -> Int {
        for i in 0..<3 where a.core[i] != b.core[i] { return a.core[i] < b.core[i] ? -1 : 1 }
        return a.rank == b.rank ? 0 : (a.rank < b.rank ? -1 : 1)
    }
    static func hex(_ raw: String, bytes: Int) -> Data? {
        let letters = Array(raw.utf8)
        guard letters.count == bytes * 2 else { return nil }
        func nibble(_ c: UInt8) -> UInt8? {
            switch c {
            case 48...57: return c - 48
            case 65...70: return c - 55
            case 97...102: return c - 87
            default: return nil
            }
        }
        var data = Data(capacity: bytes)
        for i in stride(from: 0, to: letters.count, by: 2) {
            guard let a = nibble(letters[i]), let b = nibble(letters[i+1]) else { return nil }
            data.append(a * 16 + b)
        }
        return data
    }
    static func verify(version: String, current: String, minimum: String, source: String, sha256: String,
                       size: Int64, signature: String, root: String?, dev: Bool) -> Proof? {
        guard let target = parse(version), let installed = parse(current), let floor = parse(minimum),
              target.dev == dev, installed.dev == dev, compare(target, installed) > 0,
              compare(installed, floor) >= 0, compare(target, floor) >= 0,
              (minBytes...maxBytes).contains(size), hex(sha256, bytes: 32) != nil,
              let sig = hex(signature, bytes: 64), let root, let key = hex(root, bytes: 32),
              let verifier = try? Curve25519.Signing.PublicKey(rawRepresentation: key) else { return nil }
        let prefix = dev ? "Qlink-Dev" : "Qlink"
        let name = "\(prefix)-macOS-\(target.normalized).dmg"
        let canonical = "https://github.com/Bireo/Qlink/releases/download/v\(target.normalized)/\(name)"
        let latest = "https://github.com/Bireo/Qlink/releases/latest/download/\(name)"
        guard source == canonical || (!dev && source == latest), let url = URL(string: canonical) else { return nil }
        let digest = sha256.lowercased()
        let msg = "QLINK-UPDATE-V2\n\(version.trimmingCharacters(in: .whitespacesAndNewlines))\n\(name)\n\(digest)\n\(minimum.trimmingCharacters(in: .whitespacesAndNewlines))"
        guard verifier.isValidSignature(sig, for: Data(msg.utf8)) else { return nil }
        return Proof(version: target.normalized, fileName: name, url: url, sha256: digest, size: size)
    }
    static let manifestURL = "https://github.com/Bireo/Qlink/releases/latest/download/update-manifest.json"

    static func officialAsset(_ raw: String, version: Version, name: String) -> Bool {
        raw == "https://github.com/Bireo/Qlink/releases/download/v\(version.normalized)/\(name)"
            || (!version.dev && raw == "https://github.com/Bireo/Qlink/releases/latest/download/\(name)")
    }

    static func allowedTransport(_ url: URL?) -> Bool {
        guard let url, url.scheme?.lowercased() == "https", url.user == nil, url.password == nil,
              url.port == nil, url.fragment == nil, let host = url.host?.lowercased(),
              !url.path.isEmpty, !url.path.contains(".."), !url.path.contains("\\") else { return false }
        if host == "github.com" {
            guard url.query == nil, url.absoluteString.hasPrefix("https://github.com/Bireo/Qlink/releases/") else { return false }
            let parts = url.path.split(separator: "/", omittingEmptySubsequences: false)
            guard parts.count == 7, !parts[6].isEmpty else { return false }
            if parts[4] == "latest" && parts[5] == "download" { return true }
            guard parts[4] == "download", let tag = parse(String(parts[5])) else { return false }
            return String(parts[5]) == "v" + tag.normalized
        }
        return ["objects.githubusercontent.com", "release-assets.githubusercontent.com",
                "github-releases.githubusercontent.com"].contains(host)
    }

    // A release CDN is a transport hop only. Preserve the requested asset on
    // GitHub's latest-to-version redirect; the installer already has a fixed tag.
    static func allowedRedirect(from origin: URL?, to next: URL?) -> Bool {
        guard let origin, origin.host == "github.com", allowedTransport(origin),
              let next, allowedTransport(next) else { return false }
        if next.host?.lowercased() != "github.com" { return true }
        if origin == next { return true }
        return origin.absoluteString == manifestURL
            && next.absoluteString.hasSuffix("/update-manifest.json")
    }

    static let defaultRootPublicKey = "a31fe0610fffabdd5970c1721163ac68fbaaeac1ddde6485d0c33ddf0fb4fe13"
    static func root(
        infoValue: String? = Bundle.main.object(forInfoDictionaryKey: "QlinkUpdateRootPublicKey") as? String
    ) -> String? {
        let trimmed = infoValue?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        if trimmed.isEmpty || trimmed.hasPrefix("$(") {
            return defaultRootPublicKey
        }
        return trimmed
    }
    static func current(dev: Bool) -> String {
        let raw = (Bundle.main.object(forInfoDictionaryKey: "QlinkFullVersion") as? String)
            ?? (Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String) ?? ""
        return dev && !raw.contains("-dev") ? raw + "-dev" : raw
    }
}

struct MacUpdateInfo: Equatable, Sendable {
    let version: String
    let notes: String
    let downloadURL: URL
    let sha256: String
    let size: Int64
    let mandatory: Bool
    let releasePageURL: URL
    let manifestSource: String
    let minVersion: String
    let signatureHex: String

    var noteLines: [String] {
        let trimmed = notes.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return ["性能优化与稳定性提升"] }
        let rawParts = trimmed
            .replacingOccurrences(of: "\r\n", with: "\n")
            .components(separatedBy: CharacterSet(charactersIn: "\n；;"))
            .map { $0.trimmingCharacters(in: CharacterSet(charactersIn: " \t•-·。")) }
            .filter { !$0.isEmpty }
        return rawParts.isEmpty ? [trimmed] : rawParts
    }
}

enum MacUpdateDownloadPhase: Equatable {
    case idle
    case downloading(downloaded: Int64, total: Int64, bytesPerSec: Double)
    case verifying
    case ready(URL)
    case failed(String)

    var isBusy: Bool {
        switch self {
        case .downloading, .verifying: return true
        default: return false
        }
    }
}

private enum MacUpdaterRouteError {
    static let domain = "QlinkMacUpdater"
    static let invalidContentTypeCode = -1001
}

private struct ParsedMacManifest: Sendable {
    let targetVersion: String
    let rawMacURL: String
    let notes: String
    let sha256: String
    let size: Int64
    let mandatory: Bool
    let minVersion: String
    let signatureHex: String
}

private enum DmgVerificationOutcome: Sendable {
    case ready(URL)
    case retryableFailure(String)
    case fatalFailure(String)
}

private final class MacReleaseRedirectGuard: NSObject, URLSessionTaskDelegate, @unchecked Sendable {
    static func fetchManifestData(configuration: URLSessionConfiguration) async throws -> Data {
        guard let url = URL(string: MacReleaseTrust.manifestURL) else { throw URLError(.badURL) }
        let limit = 2 * 1024 * 1024
        configuration.timeoutIntervalForRequest = 12
        configuration.timeoutIntervalForResource = 24
        configuration.httpShouldSetCookies = false
        configuration.httpCookieStorage = nil
        configuration.urlCredentialStorage = nil
        configuration.httpAdditionalHeaders = nil
        configuration.requestCachePolicy = .reloadIgnoringLocalCacheData
        let guardDelegate = MacReleaseRedirectGuard()
        let session = URLSession(configuration: configuration, delegate: guardDelegate, delegateQueue: nil)
        defer { session.invalidateAndCancel() }
        var req = URLRequest(url: url, timeoutInterval: 12)
        req.setValue("application/json", forHTTPHeaderField: "Accept")
        req.setValue("Qlink-macOS-Updater", forHTTPHeaderField: "User-Agent")
        let (stream, response) = try await session.bytes(for: req)
        guard let http = response as? HTTPURLResponse, http.statusCode == 200,
              MacReleaseTrust.allowedRedirect(from: url, to: http.url),
              response.expectedContentLength <= Int64(limit) else { throw URLError(.badServerResponse) }
        var data = Data()
        for try await byte in stream {
            guard data.count < limit else { throw URLError(.dataLengthExceedsMaximum) }
            data.append(byte)
        }
        guard !data.isEmpty else { throw URLError(.zeroByteResource) }
        return data
    }

    func urlSession(_ session: URLSession, task: URLSessionTask, willPerformHTTPRedirection response: HTTPURLResponse,
                    newRequest request: URLRequest, completionHandler: @escaping (URLRequest?) -> Void) {
        completionHandler(MacReleaseTrust.allowedRedirect(from: task.originalRequest?.url, to: request.url) ? request : nil)
    }
}

private final class MacDmgDownloadDelegate: NSObject, URLSessionDownloadDelegate, @unchecked Sendable {
    let delegateQueue: OperationQueue
    private let workQueue: DispatchQueue
    private let expectedBytes: Int64
    private let onProgress: @Sendable (Int64, Int64, Double) -> Void
    private let onComplete: @Sendable (Result<URL, Error>) -> Void

    private var lastSampleTime = ProcessInfo.processInfo.systemUptime
    private var lastSampleBytes: Int64 = 0
    private var smoothedSpeed: Double = 0
    private var validatedResponse: Bool = false
    private var finished: Bool = false

    init(
        expectedBytes: Int64,
        onProgress: @escaping @Sendable (Int64, Int64, Double) -> Void,
        onComplete: @escaping @Sendable (Result<URL, Error>) -> Void
    ) {
        self.expectedBytes = expectedBytes
        self.onProgress = onProgress
        self.onComplete = onComplete
        let queue = DispatchQueue(label: "io.qlink.macos.updater.dl")
        let opQueue = OperationQueue()
        opQueue.maxConcurrentOperationCount = 1
        opQueue.underlyingQueue = queue
        self.workQueue = queue
        self.delegateQueue = opQueue
        super.init()
    }

    func stop() {
        workQueue.async { [weak self] in self?.finished = true }
    }

    private func failOnQueue(_ error: Error, cancelTask: URLSessionDownloadTask?) {
        guard !finished else { return }
        finished = true
        cancelTask?.cancel()
        onComplete(.failure(error))
    }

    private func finishSuccessOnQueue(_ stagingURL: URL) {
        guard !finished else { return }
        finished = true
        onComplete(.success(stagingURL))
    }

    func urlSession(_ session: URLSession, task: URLSessionTask, willPerformHTTPRedirection response: HTTPURLResponse,
                    newRequest request: URLRequest, completionHandler: @escaping (URLRequest?) -> Void) {
        completionHandler(MacReleaseTrust.allowedRedirect(from: task.originalRequest?.url, to: request.url) ? request : nil)
    }

    func urlSession(
        _ session: URLSession,
        downloadTask: URLSessionDownloadTask,
        didWriteData bytesWritten: Int64,
        totalBytesWritten: Int64,
        totalBytesExpectedToWrite: Int64
    ) {
        if totalBytesWritten > expectedBytes || (totalBytesExpectedToWrite > 0 && totalBytesExpectedToWrite != expectedBytes) {
            failOnQueue(NSError(domain: MacUpdaterRouteError.domain, code: -9, userInfo: [NSLocalizedDescriptionKey: MacReleaseTrust.manual]), cancelTask: downloadTask)
            return
        }
        guard !finished else { return }

        if !validatedResponse {
            guard let http = downloadTask.response as? HTTPURLResponse, http.statusCode == 200,
                  MacReleaseTrust.allowedRedirect(from: downloadTask.originalRequest?.url, to: http.url),
                  !MacAppUpdater.isRejectedBinaryContentType(http) else {
                failOnQueue(URLError(.badServerResponse), cancelTask: downloadTask)
                return
            }
            validatedResponse = true
        }
        let now = ProcessInfo.processInfo.systemUptime
        let dt = now - lastSampleTime
        if dt >= 0.25 {
            let instant = Double(max(0, totalBytesWritten - lastSampleBytes)) / dt
            smoothedSpeed = smoothedSpeed == 0 ? instant : (smoothedSpeed * 0.65 + instant * 0.35)
            lastSampleTime = now
            lastSampleBytes = totalBytesWritten
        }
        onProgress(totalBytesWritten, totalBytesExpectedToWrite, smoothedSpeed)

    }

    func urlSession(
        _ session: URLSession,
        downloadTask: URLSessionDownloadTask,
        didFinishDownloadingTo location: URL
    ) {
        guard !finished else { return }
        guard let http = downloadTask.response as? HTTPURLResponse, http.statusCode == 200,
              MacReleaseTrust.allowedRedirect(from: downloadTask.originalRequest?.url, to: http.url) else {
            failOnQueue(URLError(.badServerResponse), cancelTask: nil)
            return
        }
        if MacAppUpdater.isRejectedBinaryContentType(downloadTask.response) {
            failOnQueue(
                NSError(
                    domain: MacUpdaterRouteError.domain,
                    code: MacUpdaterRouteError.invalidContentTypeCode,
                    userInfo: [NSLocalizedDescriptionKey: "下载源返回了无效内容类型"]
                ),
                cancelTask: nil
            )
            return
        }
        let staging = FileManager.default.temporaryDirectory
            .appendingPathComponent("qlink-update-\(UUID().uuidString).dmg.part")
        do {
            if FileManager.default.fileExists(atPath: staging.path) {
                try FileManager.default.removeItem(at: staging)
            }
            try FileManager.default.moveItem(at: location, to: staging)
            finishSuccessOnQueue(staging)
        } catch {
            failOnQueue(error, cancelTask: nil)
        }
    }

    func urlSession(_ session: URLSession, task: URLSessionTask, didCompleteWithError error: Error?) {
        guard !finished else { return }
        failOnQueue(error ?? URLError(.badServerResponse), cancelTask: nil)
    }
}

@MainActor
final class MacAppUpdater: ObservableObject {
    static let shared = MacAppUpdater()

    @Published var checking: Bool = false
    @Published var availableUpdate: MacUpdateInfo? = nil
    @Published var showUpdateSheet: Bool = false
    @Published var statusText: String = ""
    @Published var downloadPhase: MacUpdateDownloadPhase = .idle

    private var activeSession: URLSession? = nil
    private var activeTask: URLSessionDownloadTask? = nil
    private var activeDelegate: MacDmgDownloadDelegate? = nil
    private var downloadGeneration: UInt64 = 0
    private var hasRunStartupCheck: Bool = false
    private let skippedVersionKey = "qlink.mac.skippedUpdateVersion"

    var currentVersion: String {
        (Bundle.main.infoDictionary?["CFBundleShortVersionString"] as? String)?
            .trimmingCharacters(in: .whitespacesAndNewlines)
            .nilIfEmpty ?? "2.3.3"
    }

    nonisolated static func isOfficialGitHubReleaseURL(_ raw: String) -> Bool {
        guard let url = URL(string: raw), url.host == "github.com" else { return false }
        return MacReleaseTrust.allowedTransport(url)
    }

    nonisolated static func isRejectedBinaryContentType(_ response: URLResponse?) -> Bool {
        guard let http = response as? HTTPURLResponse else { return false }
        let mime = (http.mimeType ?? "").lowercased()
        let rawHeader = (http.value(forHTTPHeaderField: "Content-Type") ?? "").lowercased()
        let combined = mime + ";" + rawHeader
        return combined.contains("text/html")
            || combined.contains("application/json")
            || combined.contains("application/xhtml+xml")
    }

    func checkOnStartupIfNeeded(account: MacAccountStore) {
        guard !hasRunStartupCheck else { return }
        hasRunStartupCheck = true
        guard account.autoCheckUpdate else { return }
        Task {
            try? await Task.sleep(nanoseconds: 2_000_000_000)
            await checkForUpdate(account: account, manual: false)
        }
    }

    private nonisolated static func parseManifest(_ data: Data) -> ParsedMacManifest? {
        guard let obj = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any] else {
            return nil
        }
        let macObj = (obj["platforms"] as? [String: Any])?["macos"] as? [String: Any] ?? obj["macos"] as? [String: Any]
        let macVer = (macObj?["version"] as? String)?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        let topVer = (obj["version"] as? String)?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        guard let target = MacReleaseTrust.parse(topVer),
              macVer.isEmpty || MacReleaseTrust.parse(macVer)?.normalized == target.normalized else { return nil }
        let targetVer = topVer
        let rawMacURL = (macObj?["url"] as? String)?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        let notes = (obj["notes"] as? String)?.trimmingCharacters(in: .whitespacesAndNewlines)
            .nilIfEmpty ?? "性能优化与稳定性提升"
        let sha256 = (macObj?["sha256"] as? String)?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        let statedSize = macObj?["size"] as? NSNumber
        let size = statedSize.map { $0.doubleValue == Double($0.int64Value) ? $0.int64Value : 0 } ?? 0
        let mandatory = false // Legacy signed tuple does not authenticate mandatory/notes.
        let minimum = (obj["min_version"] as? String)?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        let signature = ((macObj?["ed25519_sig"] as? String) ?? (obj["ed25519_sig"] as? String) ?? "").trimmingCharacters(in: .whitespacesAndNewlines)

        return ParsedMacManifest(
            targetVersion: targetVer,
            rawMacURL: rawMacURL,
            notes: notes,
            sha256: sha256,
            size: size,
            mandatory: mandatory,
            minVersion: minimum,
            signatureHex: signature
        )
    }

    func checkForUpdate(account: MacAccountStore, manual: Bool) async {
        guard !checking else { return }
        checking = true
        defer { checking = false }

        let cfg = account.configuredHttpSession.configuration.copy() as? URLSessionConfiguration
            ?? URLSessionConfiguration.ephemeral
        let manifest: ParsedMacManifest
        do {
            let data = try await MacReleaseRedirectGuard.fetchManifestData(configuration: cfg)
            guard let parsed = Self.parseManifest(data) else { throw URLError(.cannotParseResponse) }
            manifest = parsed
        } catch {
            if manual {
                statusText = "无法读取 GitHub 更新清单，请稍后重试"
                account.showToast(statusText)
            }
            return
        }
        let targetVer = manifest.targetVersion
        let isDev = DevTelemetry.isDevChannel
        guard let target = MacReleaseTrust.parse(targetVer), target.dev == isDev else {
            if manual { account.showToast("当前通道暂无更新") }
            return
        }
        if Self.isVersionNewer(targetVer, than: MacReleaseTrust.current(dev: isDev)) {
            let rawUrl = manifest.rawMacURL
            let prefix = isDev ? "Qlink-Dev" : "Qlink"
            let name = "\(prefix)-macOS-\(target.normalized).dmg"
            guard MacReleaseTrust.officialAsset(rawUrl, version: target, name: name),
                  let dlUrl = URL(string: rawUrl),
                  let pageUrl = URL(string: "https://github.com/Bireo/Qlink/releases") else {
                if manual { account.showToast(MacReleaseTrust.manual) }
                return
            }

            let info = MacUpdateInfo(
                version: targetVer,
                notes: manifest.notes,
                downloadURL: dlUrl,
                sha256: manifest.sha256,
                size: manifest.size,
                mandatory: false,
                releasePageURL: pageUrl,
                manifestSource: rawUrl,
                minVersion: manifest.minVersion,
                signatureHex: manifest.signatureHex
            )
            if availableUpdate != info {
                cancelDownload()
                downloadPhase = .idle
            }
            availableUpdate = info
            statusText = "发现新版本 v\(targetVer)（当前 v\(currentVersion)）"

            let skipped = UserDefaults.standard.string(forKey: skippedVersionKey) ?? ""
            if manual || manifest.mandatory || skipped != targetVer {
                showUpdateSheet = true
            }
            if manual {
                account.showToast("发现新版本 v\(targetVer)")
            }
        } else {
            availableUpdate = nil
            statusText = "当前客户端 v\(currentVersion) 已是最新版本"
            if manual {
                account.showToast("当前已是最新版本 v\(currentVersion)")
            }
        }
    }

    func openUpdateSheet() {
        guard availableUpdate != nil else { return }
        showUpdateSheet = true
    }

    func dismissSheet() {
        guard availableUpdate?.mandatory != true else { return }
        showUpdateSheet = false
    }

    func skipCurrentVersion(account: MacAccountStore) {
        guard let ver = availableUpdate?.version, availableUpdate?.mandatory != true else { return }
        UserDefaults.standard.set(ver, forKey: skippedVersionKey)
        showUpdateSheet = false
        account.showToast("已忽略 v\(ver)，可随时在设置中重新更新")
    }

    func openInBrowser() {
        guard let url = URL(string: "https://github.com/Bireo/Qlink/releases") else { return }
        NSWorkspace.shared.open(url)
    }

    func cancelDownload() {
        downloadGeneration &+= 1
        activeDelegate?.stop()
        activeDelegate = nil
        activeTask?.cancel()
        activeTask = nil
        activeSession?.invalidateAndCancel()
        activeSession = nil
        if downloadPhase.isBusy { downloadPhase = .idle }
    }

    func startDownload(account: MacAccountStore) {
        guard let requested = availableUpdate else { return }
        guard !downloadPhase.isBusy else { return }
        let dev = DevTelemetry.isDevChannel
        guard let proof = MacReleaseTrust.verify(version: requested.version, current: MacReleaseTrust.current(dev: dev),
              minimum: requested.minVersion, source: requested.manifestSource, sha256: requested.sha256,
              size: requested.size, signature: requested.signatureHex, root: MacReleaseTrust.root(), dev: dev) else {
            downloadPhase = .failed(MacReleaseTrust.manual)
            return
        }
        let info = MacUpdateInfo(version: requested.version, notes: requested.notes, downloadURL: proof.url,
            sha256: proof.sha256, size: proof.size, mandatory: false, releasePageURL: requested.releasePageURL,
            manifestSource: proof.url.absoluteString, minVersion: requested.minVersion, signatureHex: requested.signatureHex)
        let cache = FileManager.default.urls(for: .cachesDirectory, in: .userDomainMask).first ?? FileManager.default.temporaryDirectory
        let updatesDir = cache.appendingPathComponent("io.qlink.macos/verified-updates", isDirectory: true)
        do { try FileManager.default.createDirectory(at: updatesDir, withIntermediateDirectories: true) }
        catch { downloadPhase = .failed(MacReleaseTrust.manual); return }
        let finalFile = updatesDir.appendingPathComponent(String(proof.fileName.dropLast(4)) + "-" + proof.sha256 + ".dmg")
        downloadGeneration &+= 1
        let generation = downloadGeneration
        if FileManager.default.fileExists(atPath: finalFile.path) {
            downloadPhase = .verifying
            Task.detached(priority: .userInitiated) { [weak self] in
                let valid = Self.isVerifiedDmg(finalFile, size: proof.size, sha256: proof.sha256)
                await MainActor.run {
                    guard let self, self.downloadGeneration == generation else { return }
                    if valid {
                        self.downloadPhase = .ready(finalFile)
                        NSWorkspace.shared.open(finalFile)
                    } else {
                        // Keep previous app and user Downloads untouched.
                        try? FileManager.default.removeItem(at: finalFile)
                        self.beginNetworkDownload(info: info, finalFile: finalFile, account: account)
                    }
                }
            }
            return
        }
        beginNetworkDownload(info: info, finalFile: finalFile, account: account)
    }

    private nonisolated static func isVerifiedDmg(_ path: URL, size: Int64, sha256: String) -> Bool {
        let actualSize = (try? FileManager.default.attributesOfItem(atPath: path.path)[.size] as? NSNumber)?.int64Value ?? 0
        guard size > 0, actualSize == size, MacReleaseTrust.hex(sha256, bytes: 32) != nil,
              computeSha256Hex(fileURL: path)?.lowercased() == sha256.lowercased() else { return false }
        // Opening a disk image is distinct from installing it; require Apple's
        // distribution/Gatekeeper trust as well as the pinned release hash.
        let assessor = Process()
        assessor.executableURL = URL(fileURLWithPath: "/usr/sbin/spctl")
        assessor.arguments = ["--assess", "--type", "open", "--context", "context:primary-signature", path.path]
        assessor.standardOutput = FileHandle.nullDevice
        assessor.standardError = FileHandle.nullDevice
        let done = DispatchSemaphore(value: 0)
        assessor.terminationHandler = { _ in done.signal() }
        do {
            try assessor.run()
            if done.wait(timeout: .now() + 20) == .timedOut {
                if assessor.isRunning { assessor.terminate() }
                return false
            }
            return assessor.terminationStatus == 0
        } catch { return false }
    }

    private func beginNetworkDownload(info: MacUpdateInfo, finalFile: URL, account: MacAccountStore) {
        cancelDownload()
        let gen = downloadGeneration
        downloadPhase = .downloading(downloaded: 0, total: info.size, bytesPerSec: 0)

        let candidateURL = info.downloadURL
        guard Self.isOfficialGitHubReleaseURL(candidateURL.absoluteString) else {
            downloadPhase = .failed(MacReleaseTrust.manual)
            return
        }
        let delegate = MacDmgDownloadDelegate(
            expectedBytes: info.size,
            onProgress: { [weak self] downloaded, expected, speed in
                let total = expected > 0 ? expected : info.size
                Task { @MainActor [weak self] in
                    guard let self, self.downloadGeneration == gen else { return }
                    if case .downloading = self.downloadPhase {
                        self.downloadPhase = .downloading(downloaded: downloaded, total: total, bytesPerSec: speed)
                    }
                }
            },
            onComplete: { [weak self] result in
                Task { @MainActor [weak self] in
                    guard let self, self.downloadGeneration == gen else {
                        if case .success(let staleFile) = result {
                            try? FileManager.default.removeItem(at: staleFile)
                        }
                        return
                    }
                    self.activeDelegate = nil
                    self.activeTask = nil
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
                    case .success(let stagingFile):
                        self.verifyAndOpenDmg(
                            stagingFile: stagingFile,
                            finalFile: finalFile,
                            info: info,
                            generation: gen
                        )
                    }
                }
            }
        )

        let cfg = account.configuredHttpSession.configuration.copy() as? URLSessionConfiguration
            ?? URLSessionConfiguration.ephemeral
        cfg.requestCachePolicy = .reloadIgnoringLocalCacheData
        cfg.timeoutIntervalForRequest = 30
        cfg.timeoutIntervalForResource = 600
        cfg.httpShouldSetCookies = false
        cfg.httpCookieStorage = nil
        cfg.urlCredentialStorage = nil
        cfg.httpAdditionalHeaders = nil
        let session = URLSession(configuration: cfg, delegate: delegate, delegateQueue: delegate.delegateQueue)
        var req = URLRequest(url: candidateURL)
        req.setValue("Qlink-macOS-Updater/\(currentVersion)", forHTTPHeaderField: "User-Agent")
        let task = session.downloadTask(with: req)
        activeDelegate = delegate
        activeSession = session
        activeTask = task
        task.resume()
    }

    private func verifyAndOpenDmg(
        stagingFile: URL,
        finalFile: URL,
        info: MacUpdateInfo,
        generation gen: UInt64
    ) {
        downloadPhase = .verifying
        let expectedSha = info.sha256
        Task.detached(priority: .userInitiated) { [weak self] in
            let fm = FileManager.default
            defer {
                if fm.fileExists(atPath: stagingFile.path) {
                    try? fm.removeItem(at: stagingFile)
                }
            }
            let outcome: DmgVerificationOutcome
            let size = (try? fm.attributesOfItem(atPath: stagingFile.path)[.size] as? NSNumber)?.int64Value ?? 0
            if size != info.size {
                outcome = .retryableFailure("下载的安装包为空，请重试或改用浏览器下载")
            } else if MacReleaseTrust.hex(expectedSha, bytes: 32) == nil ||
                      Self.computeSha256Hex(fileURL: stagingFile)?.lowercased() != expectedSha.lowercased() {
                outcome = .retryableFailure("SHA-256 完整性校验失败，请重试下载")
            } else {
                do {
                    if fm.fileExists(atPath: finalFile.path) {
                        try fm.removeItem(at: finalFile)
                    }
                    try fm.moveItem(at: stagingFile, to: finalFile)
                    if Self.isVerifiedDmg(finalFile, size: info.size, sha256: expectedSha) {
                        outcome = .ready(finalFile)
                    } else {
                        outcome = .fatalFailure(MacReleaseTrust.manual)
                    }
                } catch {
                    outcome = .fatalFailure("保存安装包失败：\(error.localizedDescription)")
                }
            }

            await MainActor.run {
                guard let self, self.downloadGeneration == gen else { return }
                switch outcome {
                case .ready(let fileURL):
                    self.downloadPhase = .ready(fileURL)
                    NSWorkspace.shared.open(fileURL)
                case .retryableFailure(let message), .fatalFailure(let message):
                    self.downloadPhase = .failed(message)
                }
            }
        }
    }

    nonisolated static func computeSha256Hex(fileURL: URL) -> String? {
        guard let handle = try? FileHandle(forReadingFrom: fileURL) else { return nil }
        defer { try? handle.close() }
        var hasher = SHA256()
        while autoreleasepool(invoking: {
            let chunk = handle.readData(ofLength: 512 * 1024)
            guard !chunk.isEmpty else { return false }
            hasher.update(data: chunk)
            return true
        }) {}
        return hasher.finalize().map { String(format: "%02x", $0) }.joined()
    }

    nonisolated static func isVersionNewer(_ lhs: String, than rhs: String) -> Bool {
        guard let a = MacReleaseTrust.parse(lhs), let b = MacReleaseTrust.parse(rhs),
              a.dev == b.dev else { return false }
        return MacReleaseTrust.compare(a, b) > 0
    }

    nonisolated static func formatBytes(_ bytes: Int64) -> String {
        guard bytes > 0 else { return "-- MB" }
        let mb = Double(bytes) / (1024.0 * 1024.0)
        if mb >= 1.0 {
            return String(format: "%.1f MB", mb)
        }
        return String(format: "%.0f KB", Double(bytes) / 1024.0)
    }
}

// MARK: - Native macOS Update Sheet Modal

struct MacUpdateSheetView: View {
    @ObservedObject var updater: MacAppUpdater
    @ObservedObject var account: MacAccountStore
    let palette: QPalette

    var body: some View {
        VStack(alignment: .leading, spacing: 18) {
            if let info = updater.availableUpdate {
                // Header
                HStack(spacing: 14) {
                    QlinkBrandMark(size: 50, isDark: palette.isDark)
                    VStack(alignment: .leading, spacing: 4) {
                        HStack(spacing: 8) {
                            Text("发现新版本 v\(info.version)")
                                .font(.system(size: 18, weight: .bold))
                                .foregroundStyle(palette.textPrimary)
                            Text("GitHub")
                                .font(.system(size: 10.5, weight: .semibold))
                                .foregroundStyle(palette.accent)
                                .padding(.horizontal, 7)
                                .padding(.vertical, 2)
                                .background(palette.accentSoft, in: Capsule())
                        }
                        Text("当前 v\(updater.currentVersion) → v\(info.version) · 安装包约 \(MacAppUpdater.formatBytes(info.size))")
                            .font(.system(size: 12))
                            .foregroundStyle(palette.textSecondary)
                    }
                    Spacer()
                    if !info.mandatory {
                        Button {
                            updater.dismissSheet()
                        } label: {
                            Image(systemName: "xmark")
                                .font(.system(size: 11, weight: .semibold))
                                .foregroundStyle(palette.textSecondary)
                                .frame(width: 26, height: 26)
                                .background(palette.bgSubtle, in: Circle())
                        }
                        .buttonStyle(.plain)
                    }
                }

                // Concise Release Notes
                VStack(alignment: .leading, spacing: 8) {
                    Text("更新内容")
                        .font(.system(size: 12, weight: .semibold))
                        .foregroundStyle(palette.textSecondary)
                    ScrollView {
                        VStack(alignment: .leading, spacing: 7) {
                            ForEach(Array(info.noteLines.enumerated()), id: \.offset) { idx, line in
                                HStack(alignment: .top, spacing: 8) {
                                    Text(String(format: "%02d", idx + 1))
                                        .font(.system(size: 10.5, weight: .bold, design: .monospaced))
                                        .foregroundStyle(palette.accent)
                                        .padding(.top, 2)
                                    Text(line)
                                        .font(.system(size: 12.5))
                                        .foregroundStyle(palette.textPrimary)
                                        .fixedSize(horizontal: false, vertical: true)
                                }
                            }
                        }
                        .frame(maxWidth: .infinity, alignment: .leading)
                    }
                    .frame(maxHeight: 115)
                }
                .padding(14)
                .background(palette.bgSubtle, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                .overlay(
                    RoundedRectangle(cornerRadius: 12, style: .continuous)
                        .strokeBorder(palette.borderHairline, lineWidth: 1)
                )

                // Download Progress / Status Area
                progressSection(info: info)

                // Action Buttons
                actionButtons(info: info)
            } else {
                VStack(spacing: 12) {
                    Text("当前客户端 v\(updater.currentVersion) 已是最新版本")
                        .font(.system(size: 14, weight: .semibold))
                        .foregroundStyle(palette.textPrimary)
                    Button("关闭") {
                        updater.showUpdateSheet = false
                    }
                    .buttonStyle(.borderedProminent)
                }
                .frame(maxWidth: .infinity)
                .padding(.vertical, 24)
            }
        }
        .padding(22)
        .frame(width: 470)
        .background(palette.bgCard)
    }

    @ViewBuilder
    private func progressSection(info: MacUpdateInfo) -> some View {
        switch updater.downloadPhase {
        case .idle:
            EmptyView()
        case .downloading(let downloaded, let total, let speed):
            let frac = total > 0 ? min(1.0, max(0.0, Double(downloaded) / Double(total))) : 0.0
            VStack(alignment: .leading, spacing: 6) {
                HStack {
                    Text("正在从 GitHub Releases 下载安装包...")
                        .font(.system(size: 12, weight: .medium))
                        .foregroundStyle(palette.textPrimary)
                    Spacer()
                    Text("\(Int(frac * 100))%")
                        .font(.system(size: 12, weight: .bold, design: .monospaced))
                        .foregroundStyle(palette.accent)
                }
                ProgressView(value: total > 0 ? frac : nil)
                    .progressViewStyle(.linear)
                    .tint(palette.accent)
                HStack {
                    Text("\(MacAppUpdater.formatBytes(downloaded)) / \(MacAppUpdater.formatBytes(total))")
                        .font(.system(size: 11, design: .monospaced))
                        .foregroundStyle(palette.textSecondary)
                    Spacer()
                    if speed > 1024 {
                        Text("\(MacAppUpdater.formatBytes(Int64(speed)))/s")
                            .font(.system(size: 11, design: .monospaced))
                            .foregroundStyle(palette.textSecondary)
                    }
                }
            }
            .padding(12)
            .background(palette.accentSoft.opacity(0.45), in: RoundedRectangle(cornerRadius: 10, style: .continuous))
        case .verifying:
            HStack(spacing: 10) {
                ProgressView()
                    .controlSize(.small)
                Text("正在校验 SHA-256 安装包完整性...")
                    .font(.system(size: 12.5, weight: .medium))
                    .foregroundStyle(palette.textPrimary)
            }
            .padding(12)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(palette.accentSoft.opacity(0.45), in: RoundedRectangle(cornerRadius: 10, style: .continuous))
        case .ready(let fileURL):
            VStack(alignment: .leading, spacing: 6) {
                HStack(spacing: 8) {
                    Image(systemName: "checkmark.seal.fill")
                        .foregroundStyle(palette.green)
                    Text("安装包已就绪并通过 SHA-256 校验")
                        .font(.system(size: 12.5, weight: .semibold))
                        .foregroundStyle(palette.textPrimary)
                }
                Text("已自动打开 \(fileURL.lastPathComponent)，将 Qlink 拖入「应用程序」替换即可完成升级。")
                    .font(.system(size: 11.5))
                    .foregroundStyle(palette.textSecondary)
            }
            .padding(12)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(palette.green.opacity(0.1), in: RoundedRectangle(cornerRadius: 10, style: .continuous))
        case .failed(let msg):
            HStack(alignment: .top, spacing: 8) {
                Image(systemName: "exclamationmark.triangle.fill")
                    .foregroundStyle(palette.red)
                Text(msg)
                    .font(.system(size: 12))
                    .foregroundStyle(palette.red)
                    .fixedSize(horizontal: false, vertical: true)
            }
            .padding(12)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(palette.red.opacity(0.1), in: RoundedRectangle(cornerRadius: 10, style: .continuous))
        }
    }

    @ViewBuilder
    private func actionButtons(info: MacUpdateInfo) -> some View {
        HStack(spacing: 10) {
            if !info.mandatory && !updater.downloadPhase.isBusy {
                Button("忽略此版本") {
                    updater.skipCurrentVersion(account: account)
                }
                .buttonStyle(.plain)
                .font(.system(size: 12))
                .foregroundStyle(palette.textSecondary)
            }

            Spacer()

            switch updater.downloadPhase {
            case .downloading:
                Button("取消下载") {
                    updater.cancelDownload()
                }
                .buttonStyle(.bordered)
                .controlSize(.regular)

            case .verifying:
                Button("校验中...") {}
                    .buttonStyle(.borderedProminent)
                    .disabled(true)

            case .ready(let fileURL):
                Button("在访达中显示") {
                    NSWorkspace.shared.activateFileViewerSelecting([fileURL])
                }
                .buttonStyle(.bordered)
                Button("打开安装包") {
                    NSWorkspace.shared.open(fileURL)
                }
                .buttonStyle(.borderedProminent)

            case .idle, .failed:
                Button("浏览器下载") {
                    updater.openInBrowser()
                }
                .buttonStyle(.bordered)

                Button(updater.downloadPhase == .idle ? "立即下载并更新" : "重新下载") {
                    updater.startDownload(account: account)
                }
                .buttonStyle(.borderedProminent)
            }
        }
    }
}

private extension String {
    var nilIfEmpty: String? {
        isEmpty ? nil : self
    }
}
#endif
