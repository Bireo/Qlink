import Foundation

struct MobileFileListResult {
    let path: String
    let entries: [RemoteDirEntry]
    let permissionNeeded: Bool
}

enum MobileFileAgent {
    private struct PollEnvelope: Decodable {
        let cmd: Command?
    }

    private struct Command: Decodable {
        let req_id: String
        let op: String
        let path: String?
        let dir: String?
        let name: String?
        let transfer_id: String?
        let size: UInt64?
    }

    private struct ErrorEnvelope: Decodable {
        let error: String?
    }

    private struct ListEntryDTO: Decodable {
        let name: String
        let is_dir: Bool
        let size: UInt64?
        let modified_unix_s: UInt64?
    }

    private struct ListResponseDTO: Decodable {
        let path: String?
        let entries: [ListEntryDTO]?
        let permission_needed: Bool?
        let error: String?
    }

    private struct UploadResponseDTO: Decodable {
        let ok: Bool?
        let bytes: UInt64?
        let error: String?
    }

    private static let sessionLock = NSLock()
    private static var _httpSession: URLSession = .shared
    private static var _pollSession: URLSession = makePollSession(proxyDict: nil)
    private static var _transferSession: URLSession = makeTransferSession(proxyDict: nil)

    static var httpSession: URLSession {
        get {
            sessionLock.lock()
            defer { sessionLock.unlock() }
            return _httpSession
        }
        set {
            let proxyDict = newValue.configuration.connectionProxyDictionary
            let nextPoll = makePollSession(proxyDict: proxyDict)
            let nextTransfer = makeTransferSession(proxyDict: proxyDict)
            sessionLock.lock()
            _httpSession = newValue
            _pollSession = nextPoll
            _transferSession = nextTransfer
            sessionLock.unlock()
        }
    }

    private static var pollSession: URLSession {
        sessionLock.lock()
        defer { sessionLock.unlock() }
        return _pollSession
    }

    private static var transferSession: URLSession {
        sessionLock.lock()
        defer { sessionLock.unlock() }
        return _transferSession
    }

    private static func makePollSession(proxyDict: [AnyHashable: Any]?) -> URLSession {
        let cfg = URLSessionConfiguration.ephemeral
        cfg.timeoutIntervalForRequest = 40
        cfg.timeoutIntervalForResource = 45
        cfg.requestCachePolicy = .reloadIgnoringLocalCacheData
        cfg.waitsForConnectivity = false
        if let proxyDict, !proxyDict.isEmpty {
            cfg.connectionProxyDictionary = proxyDict
        }
        return URLSession(configuration: cfg)
    }

    private static func makeTransferSession(proxyDict: [AnyHashable: Any]?) -> URLSession {
        let cfg = URLSessionConfiguration.ephemeral
        cfg.timeoutIntervalForRequest = 60
        cfg.timeoutIntervalForResource = 600
        cfg.requestCachePolicy = .reloadIgnoringLocalCacheData
        cfg.waitsForConnectivity = false
        if let proxyDict, !proxyDict.isEmpty {
            cfg.connectionProxyDictionary = proxyDict
        }
        return URLSession(configuration: cfg)
    }

    static func isMobileOs(_ osName: String) -> Bool {
        let lower = osName.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        return lower.contains("ios")
            || lower.contains("android")
            || lower.contains("ipad")
            || lower.contains("iphone")
    }

    static func documentsRoot() -> URL {
        let fm = FileManager.default
        let docs = fm.urls(for: .documentDirectory, in: .userDomainMask).first
            ?? fm.temporaryDirectory
        try? fm.createDirectory(at: docs, withIntermediateDirectories: true)
        let downloads = docs.appendingPathComponent("QlinkDownloads", isDirectory: true)
        if !fm.fileExists(atPath: downloads.path) {
            try? fm.createDirectory(at: downloads, withIntermediateDirectories: true)
        }
        return docs.standardizedFileURL.resolvingSymlinksInPath()
    }

    static func resolveSafeURL(_ rawPath: String?, allowRoot: Bool = true) throws -> (url: URL, displayPath: String) {
        let root = documentsRoot()
        let rootPath = root.path
        let normalized = (rawPath ?? "")
            .trimmingCharacters(in: .whitespacesAndNewlines)
            .replacingOccurrences(of: "\\", with: "/")
        if normalized.contains("\0") {
            throw makeError("路径包含非法字符")
        }

        let effective: String
        switch normalized.uppercased() {
        case "", "/", ".", "ROOT", "HOME", "DOCUMENTS", "DESKTOP":
            effective = ""
        case "DOWNLOADS":
            effective = "QlinkDownloads"
        default:
            effective = normalized
        }

        let rawSegments = effective.split(separator: "/", omittingEmptySubsequences: true)
        var segments: [String] = []
        segments.reserveCapacity(rawSegments.count)
        for segSub in rawSegments {
            let seg = String(segSub)
            if seg == "." { continue }
            if seg == ".." {
                throw makeError("不允许越界访问上级目录")
            }
            segments.append(seg)
        }

        if segments.isEmpty {
            if !allowRoot {
                throw makeError("不允许对根目录执行此操作")
            }
            return (root, "/")
        }

        let candidate = segments
            .reduce(root) { $0.appendingPathComponent($1) }
            .standardizedFileURL
        guard isPathConfined(candidate, insideRootPath: rootPath) else {
            throw makeError("路径超出应用文档目录范围")
        }

        let fm = FileManager.default
        if fm.fileExists(atPath: candidate.path) {
            let resolved = candidate.resolvingSymlinksInPath()
            guard isPathConfined(resolved, insideRootPath: rootPath) else {
                throw makeError("不允许访问文档目录外的符号链接")
            }
        } else {
            // Verify the deepest existing ancestor does not symlink outside Documents/
            var ancestor = candidate.deletingLastPathComponent()
            while ancestor.path.count > rootPath.count && !fm.fileExists(atPath: ancestor.path) {
                let parent = ancestor.deletingLastPathComponent()
                if parent.path == ancestor.path { break }
                ancestor = parent
            }
            let resolvedAncestor = ancestor.resolvingSymlinksInPath()
            guard isPathConfined(resolvedAncestor, insideRootPath: rootPath) else {
                throw makeError("目标父目录超出文档目录范围")
            }
        }

        return (candidate, "/" + segments.joined(separator: "/"))
    }

    private static func isPathConfined(_ url: URL, insideRootPath rootPath: String) -> Bool {
        let p = url.standardizedFileURL.path
        return p == rootPath || p.hasPrefix(rootPath + "/")
    }

    // MARK: - Foreground Long-Poll Agent Loop

    static func runLoop(hubHttp: String, token: String, deviceId: String) async {
        guard !token.isEmpty, !deviceId.isEmpty else { return }
        _ = documentsRoot()
        let base = HubAccountClient.normalizeHttp(hubHttp)
        let pollUrlStr = "\(base)/api/mobile-files/poll?device_id=\(encodeQueryValue(deviceId))"
        guard let pollURL = URL(string: pollUrlStr) else { return }

        var consecutiveFailures = 0
        while !Task.isCancelled {
            var req = URLRequest(url: pollURL, timeoutInterval: 35)
            req.httpMethod = "GET"
            req.cachePolicy = .reloadIgnoringLocalCacheData
            req.setValue("application/json", forHTTPHeaderField: "Accept")
            req.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")

            do {
                let (data, response) = try await pollSession.data(for: req)
                if Task.isCancelled { break }
                let status = (response as? HTTPURLResponse)?.statusCode ?? 0

                if status == 404 {
                    // Older Hub without /api/mobile-files routes; stop quietly.
                    break
                }
                if status == 401 {
                    // Token invalid or expired; wait before exiting/retrying.
                    break
                }
                if status == 403 {
                    // Device may not be bound yet; back off briefly and retry.
                    consecutiveFailures += 1
                    let delaySec = min(15, 2 * consecutiveFailures)
                    try? await Task.sleep(nanoseconds: UInt64(delaySec) * 1_000_000_000)
                    continue
                }
                guard (200...299).contains(status) else {
                    consecutiveFailures += 1
                    let delaySec = min(10, max(2, consecutiveFailures * 2))
                    try? await Task.sleep(nanoseconds: UInt64(delaySec) * 1_000_000_000)
                    continue
                }

                consecutiveFailures = 0
                if let env = try? JSONDecoder().decode(PollEnvelope.self, from: data),
                   let cmd = env.cmd {
                    let hub = hubHttp
                    let tok = token
                    Task {
                        await handleCommand(cmd, hubHttp: hub, token: tok)
                    }
                }
            } catch let err as URLError where err.code == .cancelled {
                break
            } catch is CancellationError {
                break
            } catch {
                if Task.isCancelled { break }
                consecutiveFailures += 1
                let delayMs = min(8_000, max(1_500, consecutiveFailures * 1_500))
                try? await Task.sleep(nanoseconds: UInt64(delayMs) * 1_000_000)
            }
        }
    }

    private static func handleCommand(_ cmd: Command, hubHttp: String, token: String) async {
        switch cmd.op {
        case "list":
            do {
                let (dirURL, displayPath) = try resolveSafeURL(cmd.path, allowRoot: true)
                var isDir: ObjCBool = false
                guard FileManager.default.fileExists(atPath: dirURL.path, isDirectory: &isDir),
                      isDir.boolValue else {
                    await sendReply(hubHttp: hubHttp, token: token, reqId: cmd.req_id, error: "目录不存在")
                    return
                }
                let urls = try FileManager.default.contentsOfDirectory(
                    at: dirURL,
                    includingPropertiesForKeys: [.isDirectoryKey, .fileSizeKey, .contentModificationDateKey],
                    options: [.skipsHiddenFiles]
                )
                let entries: [RemoteDirEntry] = urls.compactMap { item in
                    let values = try? item.resourceValues(forKeys: [.isDirectoryKey, .fileSizeKey, .contentModificationDateKey])
                    let itemIsDir = values?.isDirectory ?? false
                    let size = itemIsDir ? 0 : UInt64(max(0, values?.fileSize ?? 0))
                    let modSec = UInt64(max(0, Int64((values?.contentModificationDate?.timeIntervalSince1970 ?? 0))))
                    return RemoteDirEntry(
                        name: item.lastPathComponent,
                        is_dir: itemIsDir,
                        size: size,
                        modified_unix_s: modSec
                    )
                }.sorted { lhs, rhs in
                    if lhs.is_dir != rhs.is_dir { return lhs.is_dir }
                    return lhs.name.localizedStandardCompare(rhs.name) == .orderedAscending
                }
                let serialized: [[String: Any]] = entries.map { e in
                    [
                        "name": e.name,
                        "is_dir": e.is_dir,
                        "size": e.size,
                        "modified_unix_s": e.modified_unix_s,
                    ]
                }
                await sendReply(
                    hubHttp: hubHttp,
                    token: token,
                    reqId: cmd.req_id,
                    payload: [
                        "path": displayPath,
                        "entries": serialized,
                    ]
                )
            } catch {
                await sendReply(hubHttp: hubHttp, token: token, reqId: cmd.req_id, error: error.localizedDescription)
            }

        case "mkdir":
            do {
                let (dirURL, displayPath) = try resolveSafeURL(cmd.path, allowRoot: false)
                try FileManager.default.createDirectory(at: dirURL, withIntermediateDirectories: true)
                await sendReply(
                    hubHttp: hubHttp,
                    token: token,
                    reqId: cmd.req_id,
                    payload: ["ok": true, "path": displayPath]
                )
            } catch {
                await sendReply(hubHttp: hubHttp, token: token, reqId: cmd.req_id, error: error.localizedDescription)
            }

        case "delete":
            do {
                let (targetURL, _) = try resolveSafeURL(cmd.path, allowRoot: false)
                guard FileManager.default.fileExists(atPath: targetURL.path) else {
                    await sendReply(hubHttp: hubHttp, token: token, reqId: cmd.req_id, error: "文件或文件夹不存在")
                    return
                }
                try FileManager.default.removeItem(at: targetURL)
                await sendReply(
                    hubHttp: hubHttp,
                    token: token,
                    reqId: cmd.req_id,
                    payload: ["ok": true]
                )
            } catch {
                await sendReply(hubHttp: hubHttp, token: token, reqId: cmd.req_id, error: error.localizedDescription)
            }

        case "push_file":
            let transferId = (cmd.transfer_id?.isEmpty == false) ? cmd.transfer_id! : cmd.req_id
            do {
                let (fileURL, _) = try resolveSafeURL(cmd.path, allowRoot: false)
                var isDir: ObjCBool = false
                guard FileManager.default.fileExists(atPath: fileURL.path, isDirectory: &isDir) else {
                    await sendReply(hubHttp: hubHttp, token: token, transferId: transferId, error: "文件不存在")
                    return
                }
                guard !isDir.boolValue else {
                    await sendReply(hubHttp: hubHttp, token: token, transferId: transferId, error: "暂不支持直接下载文件夹")
                    return
                }
                let base = HubAccountClient.normalizeHttp(hubHttp)
                let urlStr = "\(base)/api/mobile-files/transfer/\(encodePathSegment(transferId))"
                guard let url = URL(string: urlStr) else {
                    await sendReply(hubHttp: hubHttp, token: token, transferId: transferId, error: "无效的传输地址")
                    return
                }
                var req = URLRequest(url: url, timeoutInterval: 300)
                req.httpMethod = "POST"
                req.setValue("application/octet-stream", forHTTPHeaderField: "Content-Type")
                req.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
                let (data, resp) = try await transferSession.upload(for: req, fromFile: fileURL)
                let status = (resp as? HTTPURLResponse)?.statusCode ?? 500
                if !(200...299).contains(status) {
                    let msg = parseErrorMessage(from: data) ?? "发送文件失败 (\(status))"
                    await sendReply(hubHttp: hubHttp, token: token, transferId: transferId, error: msg)
                }
            } catch {
                await sendReply(hubHttp: hubHttp, token: token, transferId: transferId, error: error.localizedDescription)
            }

        case "pull_file":
            let transferId = (cmd.transfer_id?.isEmpty == false) ? cmd.transfer_id! : cmd.req_id
            do {
                let rawName = (cmd.name ?? "")
                    .trimmingCharacters(in: .whitespacesAndNewlines)
                    .replacingOccurrences(of: "/", with: "_")
                    .replacingOccurrences(of: "\\", with: "_")
                guard !rawName.isEmpty, rawName != ".", rawName != ".." else {
                    await sendReply(hubHttp: hubHttp, token: token, transferId: transferId, error: "无效文件名")
                    return
                }
                let (dirURL, displayDir) = try resolveSafeURL(cmd.dir, allowRoot: true)
                try FileManager.default.createDirectory(at: dirURL, withIntermediateDirectories: true)
                let destRel = displayDir == "/" ? "/\(rawName)" : "\(displayDir)/\(rawName)"
                let (destURL, _) = try resolveSafeURL(destRel, allowRoot: false)

                let base = HubAccountClient.normalizeHttp(hubHttp)
                let urlStr = "\(base)/api/mobile-files/transfer/\(encodePathSegment(transferId))"
                guard let url = URL(string: urlStr) else {
                    await sendReply(hubHttp: hubHttp, token: token, transferId: transferId, error: "无效的传输地址")
                    return
                }
                var req = URLRequest(url: url, timeoutInterval: 300)
                req.httpMethod = "GET"
                req.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")

                let (tmpURL, resp) = try await transferSession.download(for: req)
                defer { try? FileManager.default.removeItem(at: tmpURL) }
                let status = (resp as? HTTPURLResponse)?.statusCode ?? 500
                guard (200...299).contains(status) else {
                    let errData = (try? Data(contentsOf: tmpURL)) ?? Data()
                    let msg = parseErrorMessage(from: errData) ?? "接收文件失败 (\(status))"
                    await sendReply(hubHttp: hubHttp, token: token, transferId: transferId, error: msg)
                    return
                }

                let fm = FileManager.default
                if fm.fileExists(atPath: destURL.path) {
                    try fm.removeItem(at: destURL)
                }
                try fm.moveItem(at: tmpURL, to: destURL)
                let bytes = (try? fm.attributesOfItem(atPath: destURL.path)[.size] as? UInt64) ?? 0
                await sendReply(hubHttp: hubHttp, token: token, transferId: transferId, bytes: bytes)
            } catch {
                await sendReply(hubHttp: hubHttp, token: token, transferId: transferId, error: error.localizedDescription)
            }

        default:
            await sendReply(hubHttp: hubHttp, token: token, reqId: cmd.req_id, error: "不支持的文件操作: \(cmd.op)")
        }
    }

    private static func sendReply(
        hubHttp: String,
        token: String,
        reqId: String? = nil,
        transferId: String? = nil,
        payload: [String: Any]? = nil,
        error: String? = nil,
        bytes: UInt64? = nil
    ) async {
        let base = HubAccountClient.normalizeHttp(hubHttp)
        guard let url = URL(string: "\(base)/api/mobile-files/reply") else { return }
        var body: [String: Any] = [:]
        if let reqId, !reqId.isEmpty { body["req_id"] = reqId }
        if let transferId, !transferId.isEmpty { body["transfer_id"] = transferId }
        if let payload { body["payload"] = payload }
        if let error { body["error"] = error }
        if let bytes { body["bytes"] = bytes }

        var req = URLRequest(url: url, timeoutInterval: 15)
        req.httpMethod = "POST"
        req.setValue("application/json", forHTTPHeaderField: "Content-Type")
        req.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
        req.httpBody = try? JSONSerialization.data(withJSONObject: body)
        _ = try? await httpSession.data(for: req)
    }

    // MARK: - Caller APIs (Browse / Transfer with another Android or iOS device)

    static func listRemoteMobileDir(
        hubHttp: String,
        token: String,
        targetDeviceId: String,
        path: String
    ) async throws -> MobileFileListResult {
        let data = try await postJson(
            hubHttp: hubHttp,
            token: token,
            apiPath: "/api/mobile-files/list",
            body: [
                "target_device_id": targetDeviceId,
                "path": path,
            ]
        )
        let decoded = try JSONDecoder().decode(ListResponseDTO.self, from: data)
        if let err = decoded.error, !err.isEmpty {
            throw makeError(err)
        }
        let entries = (decoded.entries ?? []).map { dto in
            RemoteDirEntry(
                name: dto.name,
                is_dir: dto.is_dir,
                size: dto.size ?? 0,
                modified_unix_s: dto.modified_unix_s ?? 0
            )
        }
        let resolvedPath = (decoded.path?.isEmpty == false) ? decoded.path! : "/"
        return MobileFileListResult(
            path: resolvedPath,
            entries: entries,
            permissionNeeded: decoded.permission_needed ?? false
        )
    }

    static func mkdirRemoteMobile(
        hubHttp: String,
        token: String,
        targetDeviceId: String,
        path: String
    ) async throws {
        _ = try await postJson(
            hubHttp: hubHttp,
            token: token,
            apiPath: "/api/mobile-files/mkdir",
            body: [
                "target_device_id": targetDeviceId,
                "path": path,
            ]
        )
    }

    static func deleteRemoteMobileFile(
        hubHttp: String,
        token: String,
        targetDeviceId: String,
        path: String
    ) async throws {
        _ = try await postJson(
            hubHttp: hubHttp,
            token: token,
            apiPath: "/api/mobile-files/delete",
            body: [
                "target_device_id": targetDeviceId,
                "path": path,
            ]
        )
    }

    @discardableResult
    static func downloadRemoteMobileFile(
        hubHttp: String,
        token: String,
        targetDeviceId: String,
        remotePath: String,
        destinationURL: URL
    ) async throws -> UInt64 {
        let base = HubAccountClient.normalizeHttp(hubHttp)
        let urlStr = "\(base)/api/mobile-files/download?target_device_id=\(encodeQueryValue(targetDeviceId))&path=\(encodeQueryValue(remotePath))"
        guard let url = URL(string: urlStr) else {
            throw makeError("无效的下载地址")
        }
        var req = URLRequest(url: url, timeoutInterval: 300)
        req.httpMethod = "GET"
        req.cachePolicy = .reloadIgnoringLocalCacheData
        req.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")

        let (tmpURL, response) = try await transferSession.download(for: req)
        defer { try? FileManager.default.removeItem(at: tmpURL) }
        let status = (response as? HTTPURLResponse)?.statusCode ?? 500
        guard (200...299).contains(status) else {
            let errData = (try? Data(contentsOf: tmpURL)) ?? Data()
            throw makeError(parseErrorMessage(from: errData) ?? "下载失败 (\(status))", code: status)
        }

        let fm = FileManager.default
        try fm.createDirectory(at: destinationURL.deletingLastPathComponent(), withIntermediateDirectories: true)
        if fm.fileExists(atPath: destinationURL.path) {
            try fm.removeItem(at: destinationURL)
        }
        try fm.moveItem(at: tmpURL, to: destinationURL)
        return (try? fm.attributesOfItem(atPath: destinationURL.path)[.size] as? UInt64) ?? 0
    }

    @discardableResult
    static func uploadRemoteMobileFile(
        hubHttp: String,
        token: String,
        targetDeviceId: String,
        remoteDir: String,
        fileName: String,
        localFileURL: URL
    ) async throws -> UInt64 {
        let base = HubAccountClient.normalizeHttp(hubHttp)
        let urlStr = "\(base)/api/mobile-files/upload?target_device_id=\(encodeQueryValue(targetDeviceId))&dir=\(encodeQueryValue(remoteDir))&name=\(encodeQueryValue(fileName))"
        guard let url = URL(string: urlStr) else {
            throw makeError("无效的上传地址")
        }
        var req = URLRequest(url: url, timeoutInterval: 300)
        req.httpMethod = "POST"
        req.cachePolicy = .reloadIgnoringLocalCacheData
        req.setValue("application/octet-stream", forHTTPHeaderField: "Content-Type")
        req.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")

        let (data, response) = try await transferSession.upload(for: req, fromFile: localFileURL)
        let status = (response as? HTTPURLResponse)?.statusCode ?? 500
        guard (200...299).contains(status) else {
            throw makeError(parseErrorMessage(from: data) ?? "上传失败 (\(status))", code: status)
        }
        if let dto = try? JSONDecoder().decode(UploadResponseDTO.self, from: data) {
            if let err = dto.error, !err.isEmpty {
                throw makeError(err)
            }
            return dto.bytes ?? 0
        }
        return 0
    }

    // MARK: - Helpers

    private static func postJson(
        hubHttp: String,
        token: String,
        apiPath: String,
        body: [String: Any]
    ) async throws -> Data {
        let base = HubAccountClient.normalizeHttp(hubHttp)
        guard let url = URL(string: base + apiPath) else {
            throw makeError("无效的服务器地址")
        }
        var req = URLRequest(url: url, timeoutInterval: 25)
        req.httpMethod = "POST"
        req.cachePolicy = .reloadIgnoringLocalCacheData
        req.setValue("application/json", forHTTPHeaderField: "Accept")
        req.setValue("application/json", forHTTPHeaderField: "Content-Type")
        req.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
        req.httpBody = try JSONSerialization.data(withJSONObject: body)

        let (data, response) = try await httpSession.data(for: req)
        let status = (response as? HTTPURLResponse)?.statusCode ?? 500
        guard (200...299).contains(status) else {
            throw makeError(parseErrorMessage(from: data) ?? "请求失败 (\(status))", code: status)
        }
        return data
    }

    private static func parseErrorMessage(from data: Data) -> String? {
        if let decoded = try? JSONDecoder().decode(ErrorEnvelope.self, from: data),
           let msg = decoded.error, !msg.isEmpty {
            return msg
        }
        return nil
    }

    private static func encodePathSegment(_ raw: String) -> String {
        var allowed = CharacterSet.urlPathAllowed
        allowed.remove(charactersIn: "/?#&=%+")
        return raw.addingPercentEncoding(withAllowedCharacters: allowed) ?? raw
    }

    private static func encodeQueryValue(_ raw: String) -> String {
        var allowed = CharacterSet.urlQueryAllowed
        allowed.remove(charactersIn: "+&=?#/%")
        return raw.addingPercentEncoding(withAllowedCharacters: allowed) ?? raw
    }

    private static func makeError(_ message: String, code: Int = -1) -> NSError {
        NSError(domain: "Qlink.MobileFileAgent", code: code, userInfo: [NSLocalizedDescriptionKey: message])
    }
}
