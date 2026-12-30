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
    static func allowedTransport(_ url: URL?) -> Bool {
        guard let url, url.scheme?.lowercased() == "https", url.user == nil, url.password == nil,
              url.port == nil || url.port == 443, let host = url.host?.lowercased() else { return false }
        if host == "github.com" { return url.path.hasPrefix("/Bireo/Qlink/releases/") && !url.path.contains("..") }
        return ["objects.githubusercontent.com", "release-assets.githubusercontent.com", "github-releases.githubusercontent.com",
                "edgeone.gh-proxy.org", "ghproxy.net", "gh-proxy.org", "v6.gh-proxy.org", "gh-proxy.com", "hk.gh-proxy.org"].contains(host)
    }
    static func root() -> String? { Bundle.main.object(forInfoDictionaryKey: "QlinkUpdateRootPublicKey") as? String }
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

        let canonicalManifestURL = "https://github.com/Bireo/Qlink/releases/latest/download/update-manifest.json"
        let candidateURLs = AppUpdateManager.buildCandidateURLs(forCanonicalGitHubURL: canonicalManifestURL)

        let cfg = URLSessionConfiguration.ephemeral
        cfg.timeoutIntervalForRequest = 10
        cfg.timeoutIntervalForResource = 12
        cfg.requestCachePolicy = .reloadIgnoringLocalCacheData
        let session = URLSession(configuration: cfg)
        defer { session.invalidateAndCancel() }

        let manifestWinner: RemoteHostUpdateInfo? = await withTaskGroup(of: RemoteHostUpdateInfo?.self) { group in
            for url in candidateURLs {
                group.addTask {
                    var req = URLRequest(url: url, timeoutInterval: 10)
                    req.cachePolicy = .reloadIgnoringLocalCacheData
                    req.setValue("application/json", forHTTPHeaderField: "Accept")
                    req.setValue("Qlink-iOS-Updater", forHTTPHeaderField: "User-Agent")
                    guard let (data, resp) = try? await session.data(for: req),
                          let http = resp as? HTTPURLResponse,
                          (200...299).contains(http.statusCode),
                          let decoded = try? JSONDecoder().decode(UpdateManifest.self, from: data) else {
                        return nil
                    }
                    let winVer = decoded.resolvedWindowsVersion
                    guard !winVer.isEmpty else { return nil }
                    let winURL = (decoded.resolvedWindowsAsset?.url ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
                    guard winURL.isEmpty || AppUpdateManager.isCanonicalGitHubURL(winURL) else {
                        return nil
                    }
                    return RemoteHostUpdateInfo(version: winVer, notes: decoded.conciseNoteBullets)
                }
            }
            for await result in group {
                if let info = result {
                    group.cancelAll()
                    return info
                }
            }
            return nil
        }

        if let manifestWinner {
            await RemoteHostUpdateCache.shared.store(manifestWinner)
            return manifestWinner
        }

        if let apiURL = URL(string: "https://api.github.com/repos/Bireo/Qlink/releases/latest") {
            var req = URLRequest(url: apiURL, timeoutInterval: 10)
            req.cachePolicy = .reloadIgnoringLocalCacheData
            req.setValue("application/vnd.github+json", forHTTPHeaderField: "Accept")
            req.setValue("Qlink-iOS-Updater", forHTTPHeaderField: "User-Agent")
            if let (data, resp) = try? await session.data(for: req),
               let http = resp as? HTTPURLResponse,
               (200...299).contains(http.statusCode),
               let obj = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any],
               let rawTag = obj["tag_name"] as? String {
                let ver = normalizedVersion(rawTag)
                if !ver.isEmpty {
                    let notes = parseConciseNotes(obj["body"] as? String)
                    let info = RemoteHostUpdateInfo(version: ver, notes: notes)
                    await RemoteHostUpdateCache.shared.store(info)
                    return info
                }
            }
        }
        return nil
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

private enum IPADownloadFailure: LocalizedError {
    case invalidStatus(Int)
    case invalidMimeType(String)
    case slowOrStalled

    var errorDescription: String? {
        switch self {
        case .invalidStatus(let code):
            return "下载 IPA 失败 (HTTP \(code))"
        case .invalidMimeType(let mime):
            return "下载响应类型异常 (\(mime))"
        case .slowOrStalled:
            return "下载线路过慢，已切换备用线路"
        }
    }
}

private struct RouteProbeHit: Sendable {
    let url: URL
    let isDirect: Bool
    let elapsed: CFAbsoluteTime
}

private enum RouteProbeEvent: Sendable {
    case probeFinished(isDirect: Bool, hit: RouteProbeHit?)
    case directGraceElapsed
}

private struct RouteProbeOutcome: Sendable {
    let rankedURLs: [URL]
    let fastestMirrorPrefix: String?
}

private final class IOSReleaseRedirectGuard: NSObject, URLSessionTaskDelegate, @unchecked Sendable {
    func urlSession(_ session: URLSession, task: URLSessionTask, willPerformHTTPRedirection response: HTTPURLResponse,
                    newRequest request: URLRequest, completionHandler: @escaping (URLRequest?) -> Void) {
        completionHandler(IOSReleaseTrust.allowedTransport(request.url) ? request : nil)
    }
}

private final class IPADownloadDelegate: NSObject, URLSessionDownloadDelegate, @unchecked Sendable {
    private let hasFallback: Bool
    private let expectedBytes: Int64
    private let onProgress: @Sendable (Int64, Int64) -> Void
    private let onComplete: @Sendable (Result<URL, Error>) -> Void
    private let lock = NSLock()
    private let startedAt: CFAbsoluteTime
    private var lastProgressAt: CFAbsoluteTime
    private var latestBytesWritten: Int64 = 0
    private var samples: [(time: CFAbsoluteTime, bytes: Int64)]
    private var finished = false
    private weak var downloadTask: URLSessionDownloadTask?
    private var watchdogTimer: DispatchSourceTimer?

    private static let minElapsedForSpeedCheck: CFAbsoluteTime = 6.0
    private static let speedWindowSeconds: CFAbsoluteTime = 5.0
    private static let minRecentSpeedBytesPerSec: Double = Double(150 * 1024)
    private static let maxStallSeconds: CFAbsoluteTime = 12.0

    init(
        hasFallback: Bool,
        expectedBytes: Int64,
        onProgress: @escaping @Sendable (Int64, Int64) -> Void,
        onComplete: @escaping @Sendable (Result<URL, Error>) -> Void
    ) {
        let now = CFAbsoluteTimeGetCurrent()
        self.hasFallback = hasFallback
        self.expectedBytes = expectedBytes
        self.onProgress = onProgress
        self.onComplete = onComplete
        self.startedAt = now
        self.lastProgressAt = now
        self.samples = [(time: now, bytes: 0)]
        super.init()
    }

    deinit {
        stopWatchdog()
    }

    func attach(task: URLSessionDownloadTask) {
        lock.lock()
        defer { lock.unlock() }
        downloadTask = task
        guard hasFallback, !finished, watchdogTimer == nil else { return }
        let timer = DispatchSource.makeTimerSource(queue: DispatchQueue.global(qos: .utility))
        timer.schedule(deadline: .now() + 1.0, repeating: 1.0)
        timer.setEventHandler { [weak self] in
            self?.evaluateHealth()
        }
        watchdogTimer = timer
        timer.resume()
    }

    private func stopWatchdog() {
        lock.lock()
        let timer = watchdogTimer
        watchdogTimer = nil
        lock.unlock()
        timer?.cancel()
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
        let timer = watchdogTimer
        watchdogTimer = nil
        lock.unlock()

        timer?.cancel()
        onComplete(result)
    }

    private func evaluateHealth() {
        let now = CFAbsoluteTimeGetCurrent()
        var shouldAbort = false
        var taskToCancel: URLSessionDownloadTask? = nil

        lock.lock()
        if !finished && hasFallback {
            let elapsed = now - startedAt
            let stalledFor = now - lastProgressAt
            if stalledFor >= Self.maxStallSeconds {
                shouldAbort = true
            } else if elapsed >= Self.minElapsedForSpeedCheck {
                let windowStart = now - Self.speedWindowSeconds
                var anchor: (time: CFAbsoluteTime, bytes: Int64) = samples.first ?? (time: startedAt, bytes: 0)
                for sample in samples {
                    if sample.time <= windowStart {
                        anchor = sample
                    } else {
                        break
                    }
                }
                let dt = now - anchor.time
                if dt >= 4.0 {
                    let deltaBytes = max(0, latestBytesWritten - anchor.bytes)
                    let recentSpeed = Double(deltaBytes) / dt
                    if recentSpeed < Self.minRecentSpeedBytesPerSec {
                        shouldAbort = true
                    }
                }
            }
            if shouldAbort {
                taskToCancel = downloadTask
            }
        }
        lock.unlock()

        if shouldAbort {
            finishOnce(.failure(IPADownloadFailure.slowOrStalled))
            taskToCancel?.cancel()
        }
    }

    private func validateHTTPResponse(_ response: URLResponse?) -> Error? {
        guard let http = response as? HTTPURLResponse else { return nil }
        if !(200...299).contains(http.statusCode) {
            return IPADownloadFailure.invalidStatus(http.statusCode)
        }
        let mime = (http.mimeType ?? http.value(forHTTPHeaderField: "Content-Type") ?? "")
            .trimmingCharacters(in: .whitespacesAndNewlines)
        if AppUpdateManager.isRejectedDownloadMime(mime) {
            return IPADownloadFailure.invalidMimeType(mime)
        }
        return nil
    }

    func urlSession(_ session: URLSession, task: URLSessionTask, willPerformHTTPRedirection response: HTTPURLResponse,
                    newRequest request: URLRequest, completionHandler: @escaping (URLRequest?) -> Void) {
        completionHandler(IOSReleaseTrust.allowedTransport(request.url) ? request : nil)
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
        if let responseError = validateHTTPResponse(downloadTask.response) {
            finishOnce(.failure(responseError))
            downloadTask.cancel()
            return
        }

        let now = CFAbsoluteTimeGetCurrent()
        lock.lock()
        let active = !finished
        if active {
            latestBytesWritten = totalBytesWritten
            if bytesWritten > 0 {
                lastProgressAt = now
            }
            if let last = samples.last {
                if now - last.time >= 0.25 {
                    samples.append((time: now, bytes: totalBytesWritten))
                }
            } else {
                samples.append((time: now, bytes: totalBytesWritten))
            }
            let cutoff = now - Self.speedWindowSeconds
            if let anchorIdx = samples.lastIndex(where: { $0.time <= cutoff }), anchorIdx > 0 {
                samples.removeFirst(anchorIdx)
            }
        }
        lock.unlock()

        if active {
            onProgress(totalBytesWritten, totalBytesExpectedToWrite)
        }
    }

    func urlSession(
        _ session: URLSession,
        downloadTask: URLSessionDownloadTask,
        didFinishDownloadingTo location: URL
    ) {
        guard !isAlreadyFinished() else { return }
        if let responseError = validateHTTPResponse(downloadTask.response) {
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
    nonisolated static let githubMirrorPrefixes: [String] = [
        "https://edgeone.gh-proxy.org/",
        "https://ghproxy.net/",
        "https://v6.gh-proxy.org/",
        "https://gh-proxy.org/",
        "https://gh-proxy.com/",
        "https://hk.gh-proxy.org/",
    ]

    @Published var checking = false
    @Published var pendingManifest: UpdateManifest? = nil
    @Published var showUpdateSheet = false
    @Published var downloadPhase: IPADownloadPhase = .idle
    @Published var shareFileURL: URL? = nil

    private var activeHubHttp: String = HubAccountClient.defaultHubHttp
    private var activeProbeTask: Task<Void, Never>? = nil
    private var activeDownloadTask: URLSessionDownloadTask? = nil
    private var activeSession: URLSession? = nil
    private var downloadGeneration: UInt64 = 0
    private var cachedFastMirrorPrefix: String? = nil
    private var dismissedVersionInSession: String = ""

    private let skippedVersionKey = "qlink_v2_skipped_update_version"

    nonisolated static func isCanonicalGitHubURL(_ raw: String) -> Bool {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty,
              !trimmed.contains("/downloads/"),
              !trimmed.contains("8.156.41.13"),
              let url = URL(string: trimmed),
              url.scheme?.lowercased() == "https",
              let host = url.host?.lowercased() else {
            return false
        }
        return host == "github.com"
            || host == "raw.githubusercontent.com"
            || host == "objects.githubusercontent.com"
            || host == "release-assets.githubusercontent.com"
    }

    nonisolated static func buildCandidateURLs(forCanonicalGitHubURL raw: String) -> [URL] {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty,
              !trimmed.contains("/downloads/"),
              !trimmed.contains("8.156.41.13"),
              let direct = URL(string: trimmed) else {
            return []
        }
        guard isCanonicalGitHubURL(trimmed) else {
            return (trimmed.hasPrefix("https://") || trimmed.hasPrefix("http://")) ? [direct] : []
        }
        var seen = Set<String>()
        var result: [URL] = []
        if seen.insert(direct.absoluteString).inserted {
            result.append(direct)
        }
        for prefix in githubMirrorPrefixes {
            if let mirrored = URL(string: "\(prefix)\(trimmed)"),
               seen.insert(mirrored.absoluteString).inserted {
                result.append(mirrored)
            }
        }
        return result
    }

    nonisolated static func mirrorPrefix(for url: URL) -> String? {
        let raw = url.absoluteString
        return githubMirrorPrefixes.first { raw.hasPrefix($0) }
    }

    nonisolated static func isRejectedDownloadMime(_ rawMime: String) -> Bool {
        let lower = rawMime.lowercased()
        return lower.contains("text/html")
            || lower.contains("application/xhtml")
            || lower.contains("application/json")
    }

    nonisolated private static func looksLikeHtmlPayload(_ prefix: [UInt8]) -> Bool {
        guard !prefix.isEmpty else { return false }
        var idx = 0
        if prefix.count >= 3 && prefix[0] == 0xEF && prefix[1] == 0xBB && prefix[2] == 0xBF {
            idx = 3
        }
        while idx < prefix.count {
            let b = prefix[idx]
            if b == 0x20 || b == 0x09 || b == 0x0A || b == 0x0D {
                idx += 1
            } else {
                break
            }
        }
        guard idx < prefix.count else { return false }
        let ascii = String(bytes: prefix[idx...], encoding: .utf8)?.lowercased() ?? ""
        return ascii.hasPrefix("<!doc")
            || ascii.hasPrefix("<html")
            || ascii.hasPrefix("<head")
            || ascii.hasPrefix("<body")
            || ascii.hasPrefix("<script")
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

    func resolvedIpaURL(for manifest: UpdateManifest? = nil, hubHttp: String? = nil) -> URL? {
        let m = manifest ?? pendingManifest
        let ver = m?.version ?? currentVersion
        let fallback = "https://github.com/Bireo/Qlink/releases/download/v\(ver)/Qlink-iOS-\(ver).ipa"
        let raw = (m?.ios?.url ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
        // Hard rule: installers download strictly from GitHub Releases (never Aliyun /downloads/).
        if (raw.hasPrefix("http://") || raw.hasPrefix("https://")),
           !raw.contains("/downloads/"),
           !raw.contains("8.156.41.13") {
            return URL(string: raw)
        }
        if raw.hasPrefix("/downloads/") {
            let file = String(raw.dropFirst("/downloads/".count))
            if !file.isEmpty {
                return URL(string: "https://github.com/Bireo/Qlink/releases/download/v\(ver)/\(file)")
            }
        }
        return URL(string: fallback)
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
        downloadGeneration &+= 1
        activeProbeTask?.cancel()
        activeProbeTask = nil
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
                            declaredSize: proof.size, safeVer: proof.version)
                    }
                }
            }
            return
        }
        startFreshDownload(url: proof.url, finalFile: finalFile, expectedSha: proof.sha256,
            declaredSize: proof.size, safeVer: proof.version)
    }

    private func startFreshDownload(
        url: URL,
        finalFile: URL,
        expectedSha: String,
        declaredSize: Int64,
        safeVer: String
    ) {
        cancelDownload()
        let generation = downloadGeneration
        // Digest-specific cache files keep a prior user handoff intact.
        let _ = safeVer
        downloadPhase = .downloading(downloaded: 0, total: declaredSize)

        if !DevTelemetry.isDevChannel && Self.isCanonicalGitHubURL(url.absoluteString) {
            activeProbeTask = Task { [weak self] in
                let outcome = await Self.probeAndRankRoutes(forCanonicalURL: url)
                guard !Task.isCancelled else { return }
                guard let self, self.downloadGeneration == generation else { return }
                self.activeProbeTask = nil
                self.cachedFastMirrorPrefix = outcome.fastestMirrorPrefix
                let candidates = outcome.rankedURLs.isEmpty ? [url] : outcome.rankedURLs
                self.attemptDownloadCandidate(
                    candidates: candidates,
                    index: 0,
                    generation: generation,
                    finalFile: finalFile,
                    expectedSha: expectedSha,
                    declaredSize: declaredSize
                )
            }
            return
        }

        attemptDownloadCandidate(
            candidates: [url],
            index: 0,
            generation: generation,
            finalFile: finalFile,
            expectedSha: expectedSha,
            declaredSize: declaredSize
        )
    }

    private func attemptDownloadCandidate(
        candidates: [URL],
        index: Int,
        generation: UInt64,
        finalFile: URL,
        expectedSha: String,
        declaredSize: Int64
    ) {
        guard generation == downloadGeneration, index < candidates.count else { return }
        let url = candidates[index]
        let hasFallback = (index + 1) < candidates.count

        activeDownloadTask?.cancel()
        activeDownloadTask = nil
        activeSession?.invalidateAndCancel()
        activeSession = nil

        downloadPhase = .downloading(downloaded: 0, total: declaredSize)

        let delegate = IPADownloadDelegate(
            hasFallback: hasFallback,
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
                    guard let self, self.downloadGeneration == generation else { return }
                    self.activeDownloadTask = nil
                    let session = self.activeSession
                    self.activeSession = nil

                    switch result {
                    case .failure(let err):
                        session?.invalidateAndCancel()
                        if hasFallback {
                            self.attemptDownloadCandidate(
                                candidates: candidates,
                                index: index + 1,
                                generation: generation,
                                finalFile: finalFile,
                                expectedSha: expectedSha,
                                declaredSize: declaredSize
                            )
                            return
                        }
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
                            candidates: candidates,
                            index: index,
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
        guard IOSReleaseTrust.allowedTransport(url) else { downloadPhase = .failed(IOSReleaseTrust.manual); return }
        config.httpShouldSetCookies = false
        config.httpCookieStorage = nil
        config.urlCredentialStorage = nil
        let session = URLSession(configuration: config, delegate: delegate, delegateQueue: nil)
        var req = URLRequest(url: url)
        req.cachePolicy = .reloadIgnoringLocalCacheData
        req.setValue("Qlink-iOS-Updater", forHTTPHeaderField: "User-Agent")
        let task = session.downloadTask(with: req)
        delegate.attach(task: task)
        activeSession = session
        activeDownloadTask = task
        task.resume()
    }

    private func verifyAndFinalize(
        partFile: URL,
        finalFile: URL,
        expectedSha: String,
        candidates: [URL],
        index: Int,
        generation: UInt64,
        declaredSize: Int64
    ) {
        downloadPhase = .verifying
        let hasFallback = (index + 1) < candidates.count
        let currentURL = candidates[index]
        let isMirroredCandidate = Self.mirrorPrefix(for: currentURL) != nil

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
                    if hasFallback {
                        self.attemptDownloadCandidate(
                            candidates: candidates,
                            index: index + 1,
                            generation: generation,
                            finalFile: finalFile,
                            expectedSha: expectedSha,
                            declaredSize: declaredSize
                        )
                    } else {
                        self.downloadPhase = .failed("下载的 IPA 文件为空，请重试")
                    }
                }
                return
            }
            do {
                guard let actualSha = Self.computeSha256Hex(fileURL: partFile),
                      actualSha.caseInsensitiveCompare(expectedSha) == .orderedSame else {
                    await MainActor.run {
                        guard let self, self.downloadGeneration == generation else { return }
                        if isMirroredCandidate && hasFallback {
                            self.attemptDownloadCandidate(
                                candidates: candidates,
                                index: index + 1,
                                generation: generation,
                                finalFile: finalFile,
                                expectedSha: expectedSha,
                                declaredSize: declaredSize
                            )
                        } else {
                            self.downloadPhase = .failed("IPA 完整性校验失败（SHA-256 不匹配），请重试下载")
                        }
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
                    self.cachedFastMirrorPrefix = Self.mirrorPrefix(for: currentURL)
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

    nonisolated private static func probeAndRankRoutes(forCanonicalURL canonicalURL: URL) async -> RouteProbeOutcome {
        let canonicalString = canonicalURL.absoluteString
        let allMirrorURLs = githubMirrorPrefixes.compactMap { URL(string: "\($0)\(canonicalString)") }
        let probedMirrors = Array(allMirrorURLs.prefix(3))

        var probeTargets: [(url: URL, isDirect: Bool)] = [(canonicalURL, true)]
        for mirrorURL in probedMirrors {
            probeTargets.append((mirrorURL, false))
        }

        let probeConfig = URLSessionConfiguration.ephemeral
        probeConfig.timeoutIntervalForRequest = 2.5
        probeConfig.timeoutIntervalForResource = 2.5
        probeConfig.requestCachePolicy = .reloadIgnoringLocalCacheData
        probeConfig.httpShouldSetCookies = false
        probeConfig.httpCookieStorage = nil
        probeConfig.urlCredentialStorage = nil
        let probeSession = URLSession(configuration: probeConfig, delegate: IOSReleaseRedirectGuard(), delegateQueue: nil)
        defer { probeSession.invalidateAndCancel() }

        let hits: [RouteProbeHit] = await withTaskGroup(of: RouteProbeEvent.self) { group in
            for target in probeTargets {
                group.addTask {
                    let start = CFAbsoluteTimeGetCurrent()
                    var req = URLRequest(url: target.url, timeoutInterval: 2.5)
                    req.cachePolicy = .reloadIgnoringLocalCacheData
                    req.setValue("bytes=0-65535", forHTTPHeaderField: "Range")
                    req.setValue("Qlink-iOS-Updater", forHTTPHeaderField: "User-Agent")
                    do {
                        let (bytes, resp) = try await probeSession.bytes(for: req)
                        guard let http = resp as? HTTPURLResponse,
                              http.statusCode == 200 || http.statusCode == 206 else {
                            return .probeFinished(isDirect: target.isDirect, hit: nil)
                        }
                        let mime = (http.mimeType ?? http.value(forHTTPHeaderField: "Content-Type") ?? "")
                            .trimmingCharacters(in: .whitespacesAndNewlines)
                        guard !isRejectedDownloadMime(mime) else {
                            return .probeFinished(isDirect: target.isDirect, hit: nil)
                        }
                        var received = 0
                        var prefix: [UInt8] = []
                        prefix.reserveCapacity(16)
                        var iterator = bytes.makeAsyncIterator()
                        while received < 65_536 {
                            guard let byte = try await iterator.next() else { break }
                            if prefix.count < 16 {
                                prefix.append(byte)
                            }
                            received += 1
                        }
                        guard received > 0, !looksLikeHtmlPayload(prefix) else {
                            return .probeFinished(isDirect: target.isDirect, hit: nil)
                        }
                        let elapsed = CFAbsoluteTimeGetCurrent() - start
                        return .probeFinished(
                            isDirect: target.isDirect,
                            hit: RouteProbeHit(url: target.url, isDirect: target.isDirect, elapsed: elapsed)
                        )
                    } catch {
                        return .probeFinished(isDirect: target.isDirect, hit: nil)
                    }
                }
            }

            // Allow Direct GitHub its 0.45s priority window (+50ms slack), then pick the fastest mirror immediately.
            group.addTask {
                try? await Task.sleep(nanoseconds: 500_000_000)
                return .directGraceElapsed
            }

            var collected: [RouteProbeHit] = []
            var graceElapsed = false
            var directFailed = false
            var remainingProbes = probeTargets.count

            for await event in group {
                switch event {
                case .directGraceElapsed:
                    graceElapsed = true
                    if collected.contains(where: { !$0.isDirect }) {
                        group.cancelAll()
                        return collected
                    }
                case .probeFinished(let isDirect, let maybeHit):
                    remainingProbes -= 1
                    if let hit = maybeHit {
                        collected.append(hit)
                        if hit.isDirect && hit.elapsed <= 0.45 {
                            group.cancelAll()
                            return collected
                        }
                        if !hit.isDirect && (directFailed || graceElapsed) {
                            group.cancelAll()
                            return collected
                        }
                        if hit.isDirect && graceElapsed {
                            group.cancelAll()
                            return collected
                        }
                    } else if isDirect {
                        directFailed = true
                        if collected.contains(where: { !$0.isDirect }) {
                            group.cancelAll()
                            return collected
                        }
                    }
                    if remainingProbes <= 0 {
                        group.cancelAll()
                        return collected
                    }
                }
            }
            return collected
        }

        var seen = Set<String>()
        var ranked: [URL] = []
        func appendUnique(_ u: URL) {
            if seen.insert(u.absoluteString).inserted {
                ranked.append(u)
            }
        }

        let directHit = hits.first(where: { $0.isDirect })
        let mirrorHits = hits.filter { !$0.isDirect }.sorted { $0.elapsed < $1.elapsed }

        let fastestMirrorPrefix: String?
        if let directHit, directHit.elapsed <= 0.45 {
            appendUnique(canonicalURL)
            for hit in mirrorHits { appendUnique(hit.url) }
            for mirror in allMirrorURLs { appendUnique(mirror) }
            fastestMirrorPrefix = nil
        } else if let fastestMirror = mirrorHits.first,
                  (directHit == nil || fastestMirror.elapsed <= directHit!.elapsed) {
            for hit in mirrorHits { appendUnique(hit.url) }
            for mirror in allMirrorURLs { appendUnique(mirror) }
            appendUnique(canonicalURL)
            fastestMirrorPrefix = mirrorPrefix(for: fastestMirror.url)
        } else if directHit != nil {
            appendUnique(canonicalURL)
            for hit in mirrorHits { appendUnique(hit.url) }
            for mirror in allMirrorURLs { appendUnique(mirror) }
            fastestMirrorPrefix = nil
        } else {
            for mirror in allMirrorURLs { appendUnique(mirror) }
            appendUnique(canonicalURL)
            fastestMirrorPrefix = nil
        }

        return RouteProbeOutcome(rankedURLs: ranked, fastestMirrorPrefix: fastestMirrorPrefix)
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

    private func fetchLatestManifest(hubHttp: String) async throws -> UpdateManifest {
        let base = HubAccountClient.normalizeHttp(hubHttp)
        if DevTelemetry.isDevChannel {
            if let url = URL(string: "\(base)/api/update/dev") {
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
            return UpdateManifest(version: "", notes: "当前无 Dev 通道新版本", mandatory: false, ios: nil)
        }

        // Hard rule: production OTA pulls strictly from GitHub Releases + verified public HTTPS mirrors
        // + official GitHub Releases REST API fallback (zero Aliyun traffic).
        let canonicalManifestURL = "https://github.com/Bireo/Qlink/releases/latest/download/update-manifest.json"
        let candidateURLs = Self.buildCandidateURLs(forCanonicalGitHubURL: canonicalManifestURL)

        let cfg = URLSessionConfiguration.ephemeral
        cfg.timeoutIntervalForRequest = 12
        cfg.timeoutIntervalForResource = 15
        cfg.requestCachePolicy = .reloadIgnoringLocalCacheData
        let raceSession = URLSession(configuration: cfg)
        defer { raceSession.invalidateAndCancel() }

        let trustedCurrent = IOSReleaseTrust.current(dev: false)
        let rootPin = IOSReleaseTrust.root()
        let winner: UpdateManifest? = await withTaskGroup(of: UpdateManifest?.self) { group in
            for url in candidateURLs {
                group.addTask {
                    var req = URLRequest(url: url, timeoutInterval: 12)
                    req.cachePolicy = .reloadIgnoringLocalCacheData
                    req.setValue("application/json", forHTTPHeaderField: "Accept")
                    req.setValue("Qlink-iOS-Updater", forHTTPHeaderField: "User-Agent")
                    guard let (data, resp) = try? await raceSession.data(for: req),
                          let http = resp as? HTTPURLResponse,
                          (200...299).contains(http.statusCode),
                          let decoded = try? JSONDecoder().decode(UpdateManifest.self, from: data),
                          !decoded.version.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
                        return nil
                    }
                    let iosURL = (decoded.ios?.url ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
                    guard iosURL.isEmpty || Self.isCanonicalGitHubURL(iosURL) else {
                        return nil
                    }
                    return decoded
                }
            }
            var informational: UpdateManifest? = nil
            for await result in group {
                if let manifest = result {
                    if Self.verifiedIpa(manifest, current: trustedCurrent, dev: false, root: rootPin) != nil {
                        group.cancelAll()
                        return manifest
                    }
                    if informational == nil { informational = manifest }
                }
            }
            return informational
        }

        if let winner {
            return winner
        }

        // Fallback when update-manifest.json mirrors/direct all fail: query official GitHub
        // Releases REST API (avoids release-assets 302 redirect chains; only used as fallback so
        // update-manifest.json SHA-256 and mandatory flags always take precedence when reachable).
        if let apiURL = URL(string: "https://api.github.com/repos/Bireo/Qlink/releases/latest") {
            var req = URLRequest(url: apiURL, timeoutInterval: 12)
            req.cachePolicy = .reloadIgnoringLocalCacheData
            req.setValue("application/vnd.github+json", forHTTPHeaderField: "Accept")
            req.setValue("Qlink-iOS-Updater", forHTTPHeaderField: "User-Agent")
            if let (data, resp) = try? await raceSession.data(for: req),
               let http = resp as? HTTPURLResponse,
               (200...299).contains(http.statusCode),
               let obj = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any],
               let rawTag = obj["tag_name"] as? String {
                let ver = rawTag.trimmingCharacters(in: .whitespacesAndNewlines)
                    .replacingOccurrences(of: "^[vV]", with: "", options: .regularExpression)
                let notes = (obj["body"] as? String)?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
                let assets = (obj["assets"] as? [[String: Any]]) ?? []
                let ipaAsset = assets.first {
                    let name = ($0["name"] as? String)?.lowercased() ?? ""
                    return name.hasPrefix("qlink-ios-") && name.hasSuffix(".ipa")
                }
                let ipaURL = (ipaAsset?["browser_download_url"] as? String)?.trimmingCharacters(in: .whitespacesAndNewlines)
                if !ver.isEmpty,
                   let ipaURL, !ipaURL.isEmpty,
                   Self.isCanonicalGitHubURL(ipaURL) {
                    let ipaSize = (ipaAsset?["size"] as? NSNumber)?.int64Value
                    return UpdateManifest(
                        version: ver,
                        notes: notes.isEmpty ? "稳定性与体验优化" : notes,
                        mandatory: false,
                        ios: UpdatePlatformAsset(
                            url: ipaURL,
                            sha256: nil,
                            size: ipaSize,
                            altstore_source_url: "https://github.com/Bireo/Qlink/releases/latest/download/altstore-source.json"
                        )
                    )
                }
            }
        }
        throw NSError(domain: "QlinkUpdater", code: -2, userInfo: [NSLocalizedDescriptionKey: "无法连接 GitHub 更新源，请检查网络后重试"])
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
