#if os(macOS)
import AppKit
import CryptoKit
import Foundation
import SwiftUI

struct MacUpdateInfo: Equatable {
    let version: String
    let notes: String
    let downloadURL: URL
    let sha256: String
    let size: Int64
    let mandatory: Bool
    let releasePageURL: URL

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

private final class MacDmgDownloadDelegate: NSObject, URLSessionDownloadDelegate {
    private let onProgress: (Int64, Int64, Double) -> Void
    private let onComplete: (Result<URL, Error>) -> Void
    private var lastSampleTime = Date()
    private var lastSampleBytes: Int64 = 0
    private var smoothedSpeed: Double = 0
    private var finished = false

    init(
        onProgress: @escaping (Int64, Int64, Double) -> Void,
        onComplete: @escaping (Result<URL, Error>) -> Void
    ) {
        self.onProgress = onProgress
        self.onComplete = onComplete
    }

    func urlSession(
        _ session: URLSession,
        downloadTask: URLSessionDownloadTask,
        didWriteData bytesWritten: Int64,
        totalBytesWritten: Int64,
        totalBytesExpectedToWrite: Int64
    ) {
        let now = Date()
        let dt = now.timeIntervalSince(lastSampleTime)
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
        if let http = downloadTask.response as? HTTPURLResponse, !(200...299).contains(http.statusCode) {
            finished = true
            onComplete(.failure(NSError(
                domain: "QlinkMacUpdater",
                code: http.statusCode,
                userInfo: [NSLocalizedDescriptionKey: "下载失败（HTTP \(http.statusCode)）"]
            )))
            return
        }
        let staging = FileManager.default.temporaryDirectory
            .appendingPathComponent("qlink-update-\(UUID().uuidString).dmg.part")
        do {
            if FileManager.default.fileExists(atPath: staging.path) {
                try FileManager.default.removeItem(at: staging)
            }
            try FileManager.default.moveItem(at: location, to: staging)
            finished = true
            onComplete(.success(staging))
        } catch {
            finished = true
            onComplete(.failure(error))
        }
    }

    func urlSession(_ session: URLSession, task: URLSessionTask, didCompleteWithError error: Error?) {
        guard !finished, let error else { return }
        finished = true
        onComplete(.failure(error))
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
    private var hasRunStartupCheck: Bool = false
    private let skippedVersionKey = "qlink.mac.skippedUpdateVersion"

    var currentVersion: String {
        (Bundle.main.infoDictionary?["CFBundleShortVersionString"] as? String)?
            .trimmingCharacters(in: .whitespacesAndNewlines)
            .nilIfEmpty ?? "2.2.7"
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

    func checkForUpdate(account: MacAccountStore, manual: Bool) async {
        guard !checking else { return }
        checking = true
        defer { checking = false }

        // Hard rule: production updates pull strictly from GitHub Releases (zero Aliyun traffic).
        let candidates: [String] = DevTelemetry.isDevChannel
            ? [HubAccountClient.normalizeHttp(account.hubHttp) + "/api/update/dev"]
            : [
                "https://github.com/Bireo/Qlink/releases/latest/download/update-manifest.json",
                "https://typeflow.l.cd/api/qlink/update/latest",
            ]

        var matchedObj: [String: Any]? = nil
        var lastError: String? = nil

        for candidate in candidates {
            guard let url = URL(string: candidate) else { continue }
            var req = URLRequest(url: url, timeoutInterval: 15)
            req.cachePolicy = .reloadIgnoringLocalCacheData
            req.setValue("application/json", forHTTPHeaderField: "Accept")
            req.setValue("Qlink-macOS-Updater/\(currentVersion)", forHTTPHeaderField: "User-Agent")
            do {
                let (data, resp) = try await account.configuredHttpSession.data(for: req)
                let code = (resp as? HTTPURLResponse)?.statusCode ?? 500
                if (200...299).contains(code),
                   let obj = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any] {
                    matchedObj = obj
                    break
                }
                lastError = "HTTP \(code)"
            } catch {
                lastError = error.localizedDescription
            }
        }

        guard let obj = matchedObj else {
            if manual {
                let msg = "检查更新失败：\(lastError ?? "无法连接 GitHub 更新源")"
                statusText = msg
                account.showToast(msg)
            }
            return
        }

        let macObj = obj["macos"] as? [String: Any]
        let macVer = (macObj?["version"] as? String)?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        let topVer = (obj["version"] as? String)?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        let targetVer = macVer.isEmpty ? topVer : macVer

        guard !targetVer.isEmpty else {
            if manual {
                statusText = "当前客户端 v\(currentVersion) 已是最新版本"
                account.showToast("当前已是最新版本 v\(currentVersion)")
            }
            return
        }

        if Self.isVersionNewer(targetVer, than: currentVersion) {
            let rawUrl = (macObj?["url"] as? String)?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
            let fallbackUrl = "https://github.com/Bireo/Qlink/releases/download/v\(targetVer)/Qlink-macOS-\(targetVer).dmg"
            let finalUrlStr = (!rawUrl.isEmpty && !rawUrl.contains("/downloads/")) ? rawUrl : fallbackUrl
            guard let dlUrl = URL(string: finalUrlStr),
                  let pageUrl = URL(string: "https://github.com/Bireo/Qlink/releases/tag/v\(targetVer)") else {
                return
            }
            let notes = (obj["notes"] as? String)?.trimmingCharacters(in: .whitespacesAndNewlines)
                .nilIfEmpty ?? "性能优化与稳定性提升"
            let sha256 = (macObj?["sha256"] as? String)?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
            let size = (macObj?["size"] as? NSNumber)?.int64Value ?? 0
            let mandatory = (obj["mandatory"] as? Bool) ?? false

            let info = MacUpdateInfo(
                version: targetVer,
                notes: notes,
                downloadURL: dlUrl,
                sha256: sha256,
                size: size,
                mandatory: mandatory,
                releasePageURL: pageUrl
            )
            if availableUpdate?.version != info.version {
                downloadPhase = .idle
            }
            availableUpdate = info
            statusText = "发现新版本 v\(targetVer)（当前 v\(currentVersion)）"

            let skipped = UserDefaults.standard.string(forKey: skippedVersionKey) ?? ""
            if manual || mandatory || skipped != targetVer {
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
        guard let url = availableUpdate?.downloadURL else { return }
        NSWorkspace.shared.open(url)
    }

    func openReleasePage() {
        guard let url = availableUpdate?.releasePageURL else { return }
        NSWorkspace.shared.open(url)
    }

    func cancelDownload() {
        activeTask?.cancel()
        activeTask = nil
        activeSession?.invalidateAndCancel()
        activeSession = nil
        if case .downloading = downloadPhase {
            downloadPhase = .idle
        }
    }

    func startDownload(account: MacAccountStore) {
        guard let info = availableUpdate else { return }
        guard !downloadPhase.isBusy else { return }

        let downloadsDir = FileManager.default.urls(for: .downloadsDirectory, in: .userDomainMask).first
            ?? FileManager.default.temporaryDirectory
        let safeVer = info.version.replacingOccurrences(of: "[^0-9A-Za-z._-]", with: "_", options: .regularExpression)
        let finalFile = downloadsDir.appendingPathComponent("Qlink-macOS-\(safeVer).dmg")

        // Reuse already-downloaded DMG if SHA-256 matches
        if !info.sha256.isEmpty, FileManager.default.fileExists(atPath: finalFile.path) {
            downloadPhase = .verifying
            Task.detached(priority: .userInitiated) { [weak self] in
                let actual = Self.computeSha256Hex(fileURL: finalFile)
                await MainActor.run {
                    guard let self else { return }
                    if let actual, actual.caseInsensitiveCompare(info.sha256) == .orderedSame {
                        self.downloadPhase = .ready(finalFile)
                        NSWorkspace.shared.open(finalFile)
                    } else {
                        try? FileManager.default.removeItem(at: finalFile)
                        self.beginNetworkDownload(info: info, finalFile: finalFile, account: account)
                    }
                }
            }
            return
        }

        beginNetworkDownload(info: info, finalFile: finalFile, account: account)
    }

    private func beginNetworkDownload(info: MacUpdateInfo, finalFile: URL, account: MacAccountStore) {
        cancelDownload()
        downloadPhase = .downloading(downloaded: 0, total: info.size, bytesPerSec: 0)

        let delegate = MacDmgDownloadDelegate(
            onProgress: { [weak self] downloaded, expected, speed in
                let total = expected > 0 ? expected : info.size
                Task { @MainActor [weak self] in
                    guard let self else { return }
                    if case .downloading = self.downloadPhase {
                        self.downloadPhase = .downloading(downloaded: downloaded, total: total, bytesPerSec: speed)
                    }
                }
            },
            onComplete: { [weak self] result in
                Task { @MainActor [weak self] in
                    guard let self else { return }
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
                        self.verifyAndOpenDmg(stagingFile: stagingFile, finalFile: finalFile, expectedSha: info.sha256)
                    }
                }
            }
        )

        let cfg = account.configuredHttpSession.configuration.copy() as? URLSessionConfiguration
            ?? URLSessionConfiguration.ephemeral
        cfg.timeoutIntervalForRequest = 30
        cfg.timeoutIntervalForResource = 600
        let session = URLSession(configuration: cfg, delegate: delegate, delegateQueue: nil)
        var req = URLRequest(url: info.downloadURL)
        req.setValue("Qlink-macOS-Updater/\(currentVersion)", forHTTPHeaderField: "User-Agent")
        let task = session.downloadTask(with: req)
        activeSession = session
        activeTask = task
        task.resume()
    }

    private func verifyAndOpenDmg(stagingFile: URL, finalFile: URL, expectedSha: String) {
        downloadPhase = .verifying
        Task.detached(priority: .userInitiated) { [weak self] in
            let fm = FileManager.default
            defer {
                if fm.fileExists(atPath: stagingFile.path) {
                    try? fm.removeItem(at: stagingFile)
                }
            }
            let size = (try? fm.attributesOfItem(atPath: stagingFile.path)[.size] as? NSNumber)?.int64Value ?? 0
            guard size > 0 else {
                await MainActor.run {
                    self?.downloadPhase = .failed("下载的安装包为空，请重试或改用浏览器下载")
                }
                return
            }
            if !expectedSha.isEmpty {
                guard let actual = Self.computeSha256Hex(fileURL: stagingFile),
                      actual.caseInsensitiveCompare(expectedSha) == .orderedSame else {
                    await MainActor.run {
                        self?.downloadPhase = .failed("SHA-256 完整性校验失败，请重试下载")
                    }
                    return
                }
            }
            do {
                if fm.fileExists(atPath: finalFile.path) {
                    try fm.removeItem(at: finalFile)
                }
                try fm.moveItem(at: stagingFile, to: finalFile)
                await MainActor.run {
                    self?.downloadPhase = .ready(finalFile)
                    NSWorkspace.shared.open(finalFile)
                }
            } catch {
                await MainActor.run {
                    self?.downloadPhase = .failed("保存安装包失败：\(error.localizedDescription)")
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

    static func isVersionNewer(_ lhs: String, than rhs: String) -> Bool {
        let a = lhs.trimmingCharacters(in: CharacterSet(charactersIn: " vV\t\n"))
        let b = rhs.trimmingCharacters(in: CharacterSet(charactersIn: " vV\t\n"))
        guard !a.isEmpty else { return false }
        return a.compare(b, options: .numeric) == .orderedDescending
    }

    static func formatBytes(_ bytes: Int64) -> String {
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
