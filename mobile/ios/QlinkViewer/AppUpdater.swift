import CryptoKit
import Foundation
import UIKit

// Existing release-root Ed25519 metadata format; a signed app bundle must
// provision this public key. Missing/unsupported trust stays manual-only.
private enum IOSReleaseTrust {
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
        let name = "\(prefix)-iOS-\(target.normalized).ipa"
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

struct UpdatePlatformAsset: Codable, Equatable, Sendable {
    let version: String?
    let url: String?
    let sha256: String?
    let size: Int64?
    let altstore_source_url: String?
    let ed25519_sig: String?

    init(
        version: String? = nil,
        url: String?,
        sha256: String?,
        size: Int64?,
        altstore_source_url: String?,
        ed25519_sig: String? = nil
    ) {
        self.version = version
        self.url = url
        self.sha256 = sha256
        self.size = size
        self.altstore_source_url = altstore_source_url
        self.ed25519_sig = ed25519_sig
    }
}

struct UpdateManifestPlatforms: Codable, Equatable, Sendable {
    let windows: UpdatePlatformAsset?
    let windowsX64: UpdatePlatformAsset?
    let ios: UpdatePlatformAsset?

    enum CodingKeys: String, CodingKey {
        case windows
        case windowsX64 = "windows-x86_64"
        case ios
    }
}

struct RemoteHostUpdateInfo: Equatable, Sendable {
    let version: String
    let notes: [String]
}

struct UpdateManifest: Codable, Equatable, Identifiable, Sendable {
    let version: String
    let notes: String?
    let mandatory: Bool?
    let ios: UpdatePlatformAsset?
    let windows: UpdatePlatformAsset?
    let platforms: UpdateManifestPlatforms?
    let min_version: String?
    let ed25519_sig: String?

    enum CodingKeys: String, CodingKey {
        case version
        case notes
        case mandatory
        case ios
        case windows
        case platforms
        case min_version
        case ed25519_sig
    }

    init(
        version: String,
        notes: String?,
        mandatory: Bool?,
        ios: UpdatePlatformAsset?,
        windows: UpdatePlatformAsset? = nil,
        platforms: UpdateManifestPlatforms? = nil,
        min_version: String? = nil,
        ed25519_sig: String? = nil
    ) {
        self.version = version
        self.notes = notes
        self.mandatory = mandatory
        self.ios = ios
        self.windows = windows
        self.platforms = platforms
        self.min_version = min_version
        self.ed25519_sig = ed25519_sig
    }

    init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        version = try container.decodeIfPresent(String.self, forKey: .version) ?? ""
        if let singleNote = try? container.decodeIfPresent(String.self, forKey: .notes) {
            notes = singleNote
        } else if let noteList = try? container.decodeIfPresent([String].self, forKey: .notes) {
            let joined = noteList
                .map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }
                .filter { !$0.isEmpty }
                .joined(separator: "\n")
            notes = joined.isEmpty ? nil : joined
        } else {
            notes = nil
        }
        mandatory = try container.decodeIfPresent(Bool.self, forKey: .mandatory)
        ios = try container.decodeIfPresent(UpdatePlatformAsset.self, forKey: .ios)
        windows = try container.decodeIfPresent(UpdatePlatformAsset.self, forKey: .windows)
        platforms = try container.decodeIfPresent(UpdateManifestPlatforms.self, forKey: .platforms)
        min_version = try container.decodeIfPresent(String.self, forKey: .min_version)
        ed25519_sig = try container.decodeIfPresent(String.self, forKey: .ed25519_sig)
    }

    var id: String { version }
    var isMandatory: Bool { false } // Legacy signed tuple does not sign mandatory/notes metadata.
    var displayNotes: String {
        let trimmed = (notes ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
        return trimmed.isEmpty ? "性能优化与体验升级" : trimmed
    }

    var resolvedWindowsAsset: UpdatePlatformAsset? {
        platforms?.windows ?? platforms?.windowsX64 ?? windows
    }

    var resolvedWindowsVersion: String {
        let candidates = [
            platforms?.windows?.version,
            platforms?.windowsX64?.version,
            windows?.version,
            version,
        ]
        for raw in candidates {
            let cleaned = AppUpdater.normalizedVersion(raw ?? "")
            if !cleaned.isEmpty {
                return cleaned
            }
        }
        return ""
    }

    var conciseNoteBullets: [String] {
        AppUpdater.parseConciseNotes(notes)
    }
}

private actor RemoteHostUpdateCache {
    static let shared = RemoteHostUpdateCache()
    private var cachedInfo: RemoteHostUpdateInfo?
    private var fetchedAt: Date = .distantPast
    private let ttl: TimeInterval = 300

    func getFresh() -> RemoteHostUpdateInfo? {
        guard let cachedInfo, Date().timeIntervalSince(fetchedAt) < ttl else { return nil }
        return cachedInfo
    }

    func getLastKnown() -> RemoteHostUpdateInfo? {
        cachedInfo
    }

    func store(_ info: RemoteHostUpdateInfo) {
        cachedInfo = info
        fetchedAt = Date()
    }
}

enum AppUpdater {
    static func normalizedVersion(_ raw: String) -> String {
        var cleaned = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        if cleaned.hasPrefix("v") || cleaned.hasPrefix("V") {
            cleaned.removeFirst()
        }
        return cleaned.trimmingCharacters(in: .whitespacesAndNewlines)
    }

    static func compareVersions(_ lhs: String, _ rhs: String) -> ComparisonResult {
        func splitVersion(_ raw: String) -> (core: [Int], pre: String?) {
            var s = normalizedVersion(raw)
            if let plus = s.firstIndex(of: "+") {
                s = String(s[..<plus])
            }
            guard !s.isEmpty else { return ([0], nil) }
            let coreStr: String
            let preStr: String?
            if let dash = s.firstIndex(of: "-") {
                coreStr = String(s[..<dash])
                let tail = String(s[s.index(after: dash)...]).trimmingCharacters(in: .whitespacesAndNewlines)
                preStr = tail.isEmpty ? nil : tail
            } else {
                coreStr = s
                preStr = nil
            }
            let parts = coreStr.split(separator: ".").map { seg -> Int in
                let digits = seg.prefix { $0.isNumber }
                return Int(digits) ?? 0
            }
            return (parts.isEmpty ? [0] : parts, preStr)
        }

        func tokenizePreRelease(_ raw: String) -> [String] {
            var tokens: [String] = []
            var current = ""
            var currentIsDigit: Bool? = nil
            for ch in raw.lowercased() {
                if ch == "." || ch == "-" || ch == "_" {
                    if !current.isEmpty {
                        tokens.append(current)
                        current = ""
                        currentIsDigit = nil
                    }
                    continue
                }
                let isDigit = ch.isNumber
                if let prev = currentIsDigit, prev != isDigit, !current.isEmpty {
                    tokens.append(current)
                    current = String(ch)
                    currentIsDigit = isDigit
                } else {
                    current.append(ch)
                    currentIsDigit = isDigit
                }
            }
            if !current.isEmpty {
                tokens.append(current)
            }
            return tokens
        }

        let a = splitVersion(lhs)
        let b = splitVersion(rhs)
        let maxCore = max(a.core.count, b.core.count)
        for i in 0..<maxCore {
            let va = i < a.core.count ? a.core[i] : 0
            let vb = i < b.core.count ? b.core[i] : 0
            if va != vb {
                return va < vb ? .orderedAscending : .orderedDescending
            }
        }

        switch (a.pre, b.pre) {
        case (nil, nil):
            return .orderedSame
        case (nil, .some):
            return .orderedDescending
        case (.some, nil):
            return .orderedAscending
        case let (.some(pa), .some(pb)):
            let ta = tokenizePreRelease(pa)
            let tb = tokenizePreRelease(pb)
            let count = max(ta.count, tb.count)
            for i in 0..<count {
                if i >= ta.count { return .orderedAscending }
                if i >= tb.count { return .orderedDescending }
                let sa = ta[i]
                let sb = tb[i]
                if sa == sb { continue }
                if let na = Int(sa), let nb = Int(sb) {
                    return na < nb ? .orderedAscending : .orderedDescending
                }
                return sa < sb ? .orderedAscending : .orderedDescending
            }
            return .orderedSame
        }
    }

    static func parseConciseNotes(_ raw: String?) -> [String] {
        let trimmed = (raw ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else {
            return ["性能优化与体验升级"]
        }
        var bullets: [String] = []
        for rawLine in trimmed.components(separatedBy: .newlines) {
            var line = rawLine.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !line.isEmpty else { continue }
            if line.hasPrefix("#") || line.hasPrefix("---") || line.hasPrefix("```") {
                continue
            }
            while line.hasPrefix("-") || line.hasPrefix("*") || line.hasPrefix("•") || line.hasPrefix("·") {
                line = String(line.dropFirst()).trimmingCharacters(in: .whitespacesAndNewlines)
            }
            if let range = line.range(of: #"^\d+[\.\)、]\s*"#, options: .regularExpression) {
                line.removeSubrange(range)
                line = line.trimmingCharacters(in: .whitespacesAndNewlines)
            }
            guard !line.isEmpty else { continue }
            if !bullets.contains(line) {
                bullets.append(line)
            }
            if bullets.count >= 3 {
                break
            }
        }
        return bullets.isEmpty ? ["性能优化与体验升级"] : bullets
    }

    static func cachedLatestWindowsHostUpdate() async -> RemoteHostUpdateInfo? {
        await RemoteHostUpdateCache.shared.getLastKnown()
    }

    static func fetchLatestWindowsHostUpdate(forceRefresh: Bool = false) async -> RemoteHostUpdateInfo? {
        if !forceRefresh, let cached = await RemoteHostUpdateCache.shared.getFresh() {
            return cached
        }

        guard let data = try? await IOSReleaseRedirectGuard.fetchManifestData(configuration: .ephemeral),
              let manifest = try? JSONDecoder().decode(UpdateManifest.self, from: data),
              let version = IOSReleaseTrust.parse(manifest.resolvedWindowsVersion),
              version.normalized == IOSReleaseTrust.parse(manifest.version)?.normalized,
              let source = manifest.resolvedWindowsAsset?.url else { return nil }
        let prefix = version.dev ? "Qlink-Dev" : "Qlink"
        let name = "\(prefix)_\(version.normalized)_x64-setup.exe"
        guard IOSReleaseTrust.officialAsset(source, version: version, name: name) else { return nil }
        let info = RemoteHostUpdateInfo(version: version.normalized, notes: manifest.conciseNoteBullets)
        await RemoteHostUpdateCache.shared.store(info)
        return info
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
        //   while a development release reports "2.1.1-dev". On dev channel, treat bare "X.Y.Z" as preNum=1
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

private enum IPADownloadFailure: LocalizedError {
    case invalidStatus(Int)
    case invalidMimeType(String)

    var errorDescription: String? {
        switch self {
        case .invalidStatus(let code):
            return "下载 IPA 失败 (HTTP \(code))"
        case .invalidMimeType(let mime):
            return "下载响应类型异常 (\(mime))"
        }
    }
}

private final class IOSReleaseRedirectGuard: NSObject, URLSessionTaskDelegate, @unchecked Sendable {
    static func fetchManifestData(configuration: URLSessionConfiguration) async throws -> Data {
        guard let url = URL(string: IOSReleaseTrust.manifestURL) else { throw URLError(.badURL) }
        let limit = 2 * 1024 * 1024
        configuration.timeoutIntervalForRequest = 12
        configuration.timeoutIntervalForResource = 24
        configuration.httpShouldSetCookies = false
        configuration.httpCookieStorage = nil
        configuration.urlCredentialStorage = nil
        configuration.httpAdditionalHeaders = nil
        configuration.requestCachePolicy = .reloadIgnoringLocalCacheData
        let guardDelegate = IOSReleaseRedirectGuard()
        let session = URLSession(configuration: configuration, delegate: guardDelegate, delegateQueue: nil)
        defer { session.invalidateAndCancel() }
        var req = URLRequest(url: url, timeoutInterval: 12)
        req.setValue("application/json", forHTTPHeaderField: "Accept")
        req.setValue("Qlink-iOS-Updater", forHTTPHeaderField: "User-Agent")
        let (stream, response) = try await session.bytes(for: req)
        guard let http = response as? HTTPURLResponse, http.statusCode == 200,
              IOSReleaseTrust.allowedRedirect(from: url, to: http.url),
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
        completionHandler(IOSReleaseTrust.allowedRedirect(from: task.originalRequest?.url, to: request.url) ? request : nil)
    }
}

private final class IPADownloadDelegate: NSObject, URLSessionDownloadDelegate, @unchecked Sendable {
    private let expectedBytes: Int64
    private let onProgress: @Sendable (Int64, Int64) -> Void
    private let onComplete: @Sendable (Result<URL, Error>) -> Void
    private let lock = NSLock()
    private var finished = false

    init(
        expectedBytes: Int64,
        onProgress: @escaping @Sendable (Int64, Int64) -> Void,
        onComplete: @escaping @Sendable (Result<URL, Error>) -> Void
    ) {
        self.expectedBytes = expectedBytes
        self.onProgress = onProgress
        self.onComplete = onComplete
        super.init()
    }

    private func isAlreadyFinished() -> Bool {
        lock.lock()
        defer { lock.unlock() }
        return finished
    }

    private func finishOnce(_ result: Result<URL, Error>) {
        lock.lock()
        guard !finished else {
            lock.unlock()
            return
        }
        finished = true
        lock.unlock()
        onComplete(result)
    }

    private func validateHTTPResponse(_ task: URLSessionDownloadTask) -> Error? {
        guard let http = task.response as? HTTPURLResponse,
              IOSReleaseTrust.allowedRedirect(from: task.originalRequest?.url, to: http.url)
        else { return URLError(.badServerResponse) }
        if http.statusCode != 200 { return IPADownloadFailure.invalidStatus(http.statusCode) }
        let mime = (http.mimeType ?? http.value(forHTTPHeaderField: "Content-Type") ?? "")
            .trimmingCharacters(in: .whitespacesAndNewlines)
        if AppUpdateManager.isRejectedDownloadMime(mime) {
            return IPADownloadFailure.invalidMimeType(mime)
        }
        return nil
    }

    func urlSession(_ session: URLSession, task: URLSessionTask, willPerformHTTPRedirection response: HTTPURLResponse,
                    newRequest request: URLRequest, completionHandler: @escaping (URLRequest?) -> Void) {
        completionHandler(IOSReleaseTrust.allowedRedirect(from: task.originalRequest?.url, to: request.url) ? request : nil)
    }

    func urlSession(
        _ session: URLSession,
        downloadTask: URLSessionDownloadTask,
        didWriteData bytesWritten: Int64,
        totalBytesWritten: Int64,
        totalBytesExpectedToWrite: Int64
    ) {
        if totalBytesWritten > expectedBytes || (totalBytesExpectedToWrite > 0 && totalBytesExpectedToWrite != expectedBytes) {
            finishOnce(.failure(NSError(domain: "QlinkUpdater", code: -9, userInfo: [NSLocalizedDescriptionKey: IOSReleaseTrust.manual])))
            downloadTask.cancel()
            return
        }
        if let responseError = validateHTTPResponse(downloadTask) {
            finishOnce(.failure(responseError))
            downloadTask.cancel()
            return
        }

        if !isAlreadyFinished() {
            onProgress(totalBytesWritten, totalBytesExpectedToWrite)
        }
    }

    func urlSession(
        _ session: URLSession,
        downloadTask: URLSessionDownloadTask,
        didFinishDownloadingTo location: URL
    ) {
        guard !isAlreadyFinished() else { return }
        if let responseError = validateHTTPResponse(downloadTask) {
            finishOnce(.failure(responseError))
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
        } else if !isAlreadyFinished() {
            finishOnce(.failure(NSError(
                domain: "QlinkUpdater",
                code: -3,
                userInfo: [NSLocalizedDescriptionKey: "下载意外中止，请重试"]
            )))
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

    private var activeDownloadTask: URLSessionDownloadTask? = nil
    private var activeSession: URLSession? = nil
    private var downloadGeneration: UInt64 = 0
    private var dismissedVersionInSession: String = ""

    private let skippedVersionKey = "qlink_v2_skipped_update_version"

    nonisolated static func isRejectedDownloadMime(_ rawMime: String) -> Bool {
        let lower = rawMime.lowercased()
        return lower.contains("text/html")
            || lower.contains("application/xhtml")
            || lower.contains("application/json")
    }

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

    func resolvedAltStoreSourceURLString(for manifest: UpdateManifest? = nil, hubHttp: String? = nil) -> String {
        // Never let fetched metadata replace the official signing-source address.
        return "https://github.com/Bireo/Qlink/releases/latest/download/altstore-source.json"
    }

    func checkForUpdate(
        hubHttp: String,
        manual: Bool,
        onToast: ((String) -> Void)? = nil
    ) async {
        guard !checking else { return }
        checking = true
        defer { checking = false }

        do {
            let manifest = try await fetchLatestManifest()
            let latest = manifest.version.trimmingCharacters(in: .whitespacesAndNewlines)
            if !latest.isEmpty && AppVersionComparator.isNewer(latest, than: currentVersion) {
                if !manual && !manifest.isMandatory {
                    let skipped = UserDefaults.standard.string(forKey: skippedVersionKey)?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
                    if skipped == latest || dismissedVersionInSession == latest {
                        return
                    }
                }
                if pendingManifest != manifest {
                    cancelDownload()
                    shareFileURL = nil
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
        downloadGeneration &+= 1
        activeDownloadTask?.cancel()
        activeDownloadTask = nil
        activeSession?.invalidateAndCancel()
        activeSession = nil
        downloadPhase = .idle
    }

    private nonisolated static func verifiedIpa(_ manifest: UpdateManifest, current: String, dev: Bool, root: String?) -> IOSReleaseTrust.Proof? {
        guard let asset = manifest.platforms?.ios ?? manifest.ios, let source = asset.url, let sha = asset.sha256,
              let size = asset.size, let minimum = manifest.min_version else { return nil }
        if let declared = asset.version, IOSReleaseTrust.parse(declared)?.normalized != IOSReleaseTrust.parse(manifest.version)?.normalized { return nil }
        return IOSReleaseTrust.verify(version: manifest.version, current: current, minimum: minimum, source: source,
            sha256: sha, size: size, signature: asset.ed25519_sig ?? manifest.ed25519_sig ?? "", root: root, dev: dev)
    }

    func downloadAndPrepareIpa() {
        guard let manifest = pendingManifest else { return }
        let dev = DevTelemetry.isDevChannel
        guard let proof = Self.verifiedIpa(manifest, current: IOSReleaseTrust.current(dev: dev), dev: dev, root: IOSReleaseTrust.root()) else {
            downloadPhase = .failed(IOSReleaseTrust.manual)
            shareFileURL = nil
            return
        }
        cancelDownload()
        shareFileURL = nil
        let generation = downloadGeneration
        let cacheDir = Self.updatesDirectory()
        let cacheName = String(proof.fileName.dropLast(4)) + "-" + proof.sha256 + ".ipa"
        let finalFile = cacheDir.appendingPathComponent(cacheName)
        if FileManager.default.fileExists(atPath: finalFile.path) {
            downloadPhase = .verifying
            Task.detached(priority: .userInitiated) { [weak self] in
                let size = (try? FileManager.default.attributesOfItem(atPath: finalFile.path)[.size] as? NSNumber)?.int64Value ?? 0
                let actual = Self.computeSha256Hex(fileURL: finalFile)
                await MainActor.run {
                    guard let self, self.downloadGeneration == generation else { return }
                    if size == proof.size, let actual, actual.caseInsensitiveCompare(proof.sha256) == .orderedSame {
                        self.downloadPhase = .ready(finalFile)
                        self.shareFileURL = finalFile
                    } else {
                        try? FileManager.default.removeItem(at: finalFile)
                        self.startFreshDownload(url: proof.url, finalFile: finalFile, expectedSha: proof.sha256,
                            declaredSize: proof.size)
                    }
                }
            }
            return
        }
        startFreshDownload(url: proof.url, finalFile: finalFile, expectedSha: proof.sha256,
            declaredSize: proof.size)
    }

    private func startFreshDownload(
        url: URL,
        finalFile: URL,
        expectedSha: String,
        declaredSize: Int64
    ) {
        cancelDownload()
        let generation = downloadGeneration
        downloadPhase = .downloading(downloaded: 0, total: declaredSize)

        let delegate = IPADownloadDelegate(
            expectedBytes: declaredSize,
            onProgress: { [weak self] downloaded, expected in
                let total = expected > 0 ? expected : declaredSize
                Task { @MainActor [weak self] in
                    guard let self, self.downloadGeneration == generation else { return }
                    if case .downloading = self.downloadPhase {
                        self.downloadPhase = .downloading(downloaded: downloaded, total: total)
                    }
                }
            },
            onComplete: { [weak self] result in
                Task { @MainActor [weak self] in
                    guard let self, self.downloadGeneration == generation else {
                        if case .success(let staleFile) = result {
                            try? FileManager.default.removeItem(at: staleFile)
                        }
                        return
                    }
                    self.activeDownloadTask = nil
                    let session = self.activeSession
                    self.activeSession = nil

                    switch result {
                    case .failure(let err):
                        session?.invalidateAndCancel()
                        let nsErr = err as NSError
                        if nsErr.domain == NSURLErrorDomain && nsErr.code == NSURLErrorCancelled {
                            self.downloadPhase = .idle
                        } else {
                            self.downloadPhase = .failed(err.localizedDescription)
                        }
                    case .success(let partFile):
                        session?.finishTasksAndInvalidate()
                        self.verifyAndFinalize(
                            partFile: partFile,
                            finalFile: finalFile,
                            expectedSha: expectedSha,
                            generation: generation,
                            declaredSize: declaredSize
                        )
                    }
                }
            }
        )

        let config = URLSessionConfiguration.ephemeral
        config.timeoutIntervalForRequest = 30
        config.timeoutIntervalForResource = 600
        guard url.host == "github.com", IOSReleaseTrust.allowedTransport(url) else { downloadPhase = .failed(IOSReleaseTrust.manual); return }
        config.httpShouldSetCookies = false
        config.httpCookieStorage = nil
        config.urlCredentialStorage = nil
        let session = URLSession(configuration: config, delegate: delegate, delegateQueue: nil)
        var req = URLRequest(url: url)
        req.cachePolicy = .reloadIgnoringLocalCacheData
        req.setValue("Qlink-iOS-Updater", forHTTPHeaderField: "User-Agent")
        let task = session.downloadTask(with: req)
        activeSession = session
        activeDownloadTask = task
        task.resume()
    }

    private func verifyAndFinalize(
        partFile: URL,
        finalFile: URL,
        expectedSha: String,
        generation: UInt64,
        declaredSize: Int64
    ) {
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
            guard fileSize == declaredSize, IOSReleaseTrust.hex(expectedSha, bytes: 32) != nil else {
                await MainActor.run {
                    guard let self, self.downloadGeneration == generation else { return }
                    self.downloadPhase = .failed(IOSReleaseTrust.manual)
                }
                return
            }
            do {
                guard let actualSha = Self.computeSha256Hex(fileURL: partFile),
                      actualSha.caseInsensitiveCompare(expectedSha) == .orderedSame else {
                    await MainActor.run {
                        guard let self, self.downloadGeneration == generation else { return }
                        self.downloadPhase = .failed(IOSReleaseTrust.manual)
                    }
                    return
                }
            }
            do {
                if fm.fileExists(atPath: finalFile.path) {
                    try fm.removeItem(at: finalFile)
                }
                try fm.moveItem(at: partFile, to: finalFile)
                guard (try? fm.attributesOfItem(atPath: finalFile.path)[.size] as? NSNumber)?.int64Value == declaredSize,
                      Self.computeSha256Hex(fileURL: finalFile)?.lowercased() == expectedSha.lowercased() else {
                    await MainActor.run { guard let self, self.downloadGeneration == generation else { return }; self.downloadPhase = .failed(IOSReleaseTrust.manual) }
                    return
                }
                await MainActor.run {
                    guard let self, self.downloadGeneration == generation else { return }
                    self.downloadPhase = .ready(finalFile)
                    self.shareFileURL = finalFile
                }
            } catch {
                await MainActor.run {
                    guard let self, self.downloadGeneration == generation else { return }
                    self.downloadPhase = .failed("保存 IPA 文件失败：\(error.localizedDescription)")
                }
            }
        }
    }

    func openInSignerStore(scheme: String, hubHttp: String? = nil, onToast: @escaping (String) -> Void) {
        guard scheme == "sidestore" || scheme == "altstore" else { return }
        let dev = DevTelemetry.isDevChannel
        guard let manifest = pendingManifest, Self.verifiedIpa(manifest, current: IOSReleaseTrust.current(dev: dev), dev: dev, root: IOSReleaseTrust.root()) != nil else {
            onToast(IOSReleaseTrust.manual)
            if let page = URL(string: "https://github.com/Bireo/Qlink/releases") { UIApplication.shared.open(page) }
            return
        }
        // The legacy signature authenticates the IPA, not the separate source JSON.
        // Do not auto-import a network source; retain the official address for explicit verification.
        let sourceURL = resolvedAltStoreSourceURLString(hubHttp: hubHttp)
        UIPasteboard.general.string = sourceURL
        let label = scheme == "sidestore" ? "SideStore" : "AltStore"
        if let deepLink = URL(string: "\(scheme)://"), UIApplication.shared.canOpenURL(deepLink) {
            UIApplication.shared.open(deepLink)
        }
        onToast("已复制官方 \(label) 来源，请在签名工具中人工核验；也可分享已校验的 IPA。")
    }

    func copyAltStoreSource(hubHttp: String? = nil, onToast: @escaping (String) -> Void) {
        let sourceURL = resolvedAltStoreSourceURLString(hubHttp: hubHttp)
        UIPasteboard.general.string = sourceURL
        onToast("已复制官方来源，请在签名工具中人工核验")
    }

    func openIpaInSafari(hubHttp: String? = nil, onToast: @escaping (String) -> Void) {
        guard let page = URL(string: "https://github.com/Bireo/Qlink/releases") else { return }
        UIApplication.shared.open(page)
        onToast("已打开官方 Releases，请核验后下载")
    }

    private func fetchLatestManifest() async throws -> UpdateManifest {
        let data = try await IOSReleaseRedirectGuard.fetchManifestData(configuration: .ephemeral)
        let manifest = try JSONDecoder().decode(UpdateManifest.self, from: data)
        guard let version = IOSReleaseTrust.parse(manifest.version) else { throw URLError(.cannotParseResponse) }
        guard version.dev == DevTelemetry.isDevChannel else {
            return UpdateManifest(version: "", notes: nil, mandatory: false, ios: nil)
        }
        let prefix = version.dev ? "Qlink-Dev" : "Qlink"
        let name = "\(prefix)-iOS-\(version.normalized).ipa"
        guard let source = (manifest.platforms?.ios ?? manifest.ios)?.url,
              IOSReleaseTrust.officialAsset(source, version: version, name: name) else {
            throw NSError(domain: "QlinkUpdater", code: -2, userInfo: [NSLocalizedDescriptionKey: IOSReleaseTrust.manual])
        }
        return manifest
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
