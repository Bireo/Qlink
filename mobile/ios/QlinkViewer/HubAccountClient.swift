import CryptoKit
import Foundation

struct InstalledDesktopApp: Codable, Identifiable, Equatable {
    let name: String
    let target: String
    let icon: String?

    var id: String { "\(name)|\(target)" }
}

struct AccountUser: Codable {
    let id: String
    let username: String
    let display_name: String
    let email: String?
    let email_verified: Bool?
    let phone: String?
    let phone_verified: Bool?
    let is_admin: Bool?
    let bio: String?
    let avatar: String?
    let totp_enabled: Bool?
    let has_password: Bool?
    let recovery_codes_remaining: Int?

    var isAdminAccount: Bool {
        if is_admin == true { return true }
        let u = username.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        let e = (email ?? "").trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        return u == "3347567186@qq.com" || e == "3347567186@qq.com"
    }
}

struct TotpSetupResult: Codable {
    let secret: String
    let otpauth_uri: String
}

struct AccountSession: Codable, Identifiable, Equatable {
    let sid: String
    let created_at_ms: UInt64
    let exp_secs: UInt64

    var id: String { sid }
}

struct PowChallenge: Codable, Equatable {
    let challenge_id: String
    let prefix: String
    let difficulty: Int
    let expires_at: UInt64
    let sig: String
}

struct HubHealth: Codable {
    let status: String
    let online_hosts: Int?
    let sms_otp_enabled: Bool?
    let email_otp_enabled: Bool?
    let wechat_enabled: Bool?
    var allow_pure_relay: Bool?
    var allow_cf_relay: Bool?
    var latencyMs: Int = 0

    enum CodingKeys: String, CodingKey {
        case status, online_hosts, sms_otp_enabled, email_otp_enabled, wechat_enabled, allow_pure_relay, allow_cf_relay
    }
}

struct DeviceHardware: Codable, Equatable {
    let cpu: String?
    let gpu: String?
    let ram_gb: Int?
    let os_version: String?
    let screen: String?
    let lan_ip: String?
}

struct AccountDevice: Codable, Identifiable, Equatable {
    let device_id: String
    let short_id: String?
    let hostname: String
    let os_name: String
    let alias: String
    let allow_control: Bool?
    let is_favorite: Bool?
    var online: Bool
    let host_online: Bool?
    let in_control: Bool?
    let controlled_by_id: String?
    let controlled_by_name: String?
    let control_since_ms: Int64?
    let wallpaper_b64: String?
    let hardware: DeviceHardware?
    let installed_apps: [InstalledDesktopApp]?
    var mac_address: String? = nil
    var bound_at_ms: UInt64? = nil
    var last_seen_ms: UInt64? = nil
    var assets_hash: String? = nil

    var id: String { device_id }
    var displayLabel: String { alias.isEmpty ? hostname : alias }
    func isControlledByOther(localDeviceId: String) -> Bool {
        guard online, in_control == true, let byId = controlled_by_id, !byId.isEmpty else { return false }
        return byId != localDeviceId
    }
    var controllerDisplayName: String {
        let n = (controlled_by_name ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
        return n.isEmpty ? "另一台设备" : n
    }
    var formattedShortId: String {
        let digits = (short_id ?? "").filter(\.isNumber)
        if digits.count == 9 {
            let p1 = digits.prefix(3)
            let p2 = digits.dropFirst(3).prefix(3)
            let p3 = digits.suffix(3)
            return "\(p1) \(p2) \(p3)"
        }
        return (short_id?.isEmpty == false) ? short_id! : device_id
    }
    var isDesktop: Bool {
        let os = os_name.lowercased()
        return os.contains("win") || os.contains("mac") || os.contains("linux")
    }
}

struct SendCodeResult: Codable {
    let ok: Bool
    let channel: String?
    let masked_target: String?
    let expires_in_sec: Int?
    let expires_in: Int?
}

struct QrScanInfo: Codable, Identifiable {
    let ok: Bool?
    let qr_id: String
    let device_name: String
    let os_name: String
    var id: String { qr_id }
}

struct QrCreateResult: Decodable {
    let qr_id: String
    let poll_secret: String
    let qr_uri: String
    let expires_at_ms: UInt64
}

struct QrStatusResult: Decodable {
    let status: String
    let token: String?
    let user: AccountUser?
}

private struct AuthPayload: Codable {
    let token: String
    let user: AccountUser
}

private struct UserPayload: Codable {
    let user: AccountUser
}

private struct MyDevicesPayload: Codable {
    let user: AccountUser
    let allow_pure_relay: Bool?
    let allow_cf_relay: Bool?
    let devices: [AccountDevice]
}

private struct DeviceAssetsPayload: Codable {
    let device_id: String
    let assets_hash: String
    let wallpaper_b64: String?
    let installed_apps: [InstalledDesktopApp]?
}

private struct ErrorPayload: Codable {
    let error: String?
    let code: String?
    let challenge_mode: String?
    let challenge: PowChallenge?
}

enum HubAccountClient {
    static let defaultHubHttp = "https://8.156.41.13"

    private static let sessionLock = NSLock()
    private static var _httpSession: URLSession = .shared

    static var httpSession: URLSession {
        get {
            sessionLock.lock()
            defer { sessionLock.unlock() }
            return _httpSession
        }
        set {
            sessionLock.lock()
            _httpSession = newValue
            sessionLock.unlock()
        }
    }

    private static func leadingZeroBits(_ digest: SHA256.Digest) -> Int {
        var bits = 0
        for byte in digest {
            if byte == 0 {
                bits += 8
            } else {
                bits += byte.leadingZeroBitCount
                break
            }
        }
        return bits
    }

    static func solvePowChallenge(_ challenge: PowChallenge, maxAttempts: Int = 2_000_000) throws -> String {
        guard challenge.difficulty >= 1 && challenge.difficulty <= 32 else {
            throw NSError(
                domain: "Qlink",
                code: 428,
                userInfo: [NSLocalizedDescriptionKey: "安全人机校验难度参数无效 (\(challenge.difficulty))"]
            )
        }
        let targetBits = challenge.difficulty
        for nonce in 0..<maxAttempts {
            let candidate = "\(challenge.prefix):\(nonce)"
            let digest = SHA256.hash(data: Data(candidate.utf8))
            if leadingZeroBits(digest) >= targetBits {
                return String(nonce)
            }
        }
        throw NSError(domain: "Qlink", code: 428, userInfo: [NSLocalizedDescriptionKey: "安全人机校验计算超时，请重试"])
    }

    static func fetchCaptchaChallenge(hubHttp: String) async throws -> PowChallenge {
        let base = normalizeHttp(hubHttp)
        guard let url = URL(string: base + "/api/captcha/challenge") else {
            throw NSError(domain: "Qlink", code: -1, userInfo: [NSLocalizedDescriptionKey: "无效的服务器地址"])
        }
        var req = URLRequest(url: url, timeoutInterval: 15)
        req.httpMethod = "GET"
        req.cachePolicy = .reloadIgnoringLocalCacheData
        let (data, response) = try await httpSession.data(for: req)
        let status = (response as? HTTPURLResponse)?.statusCode ?? 500
        guard (200...299).contains(status) else {
            let err = try? JSONDecoder().decode(ErrorPayload.self, from: data)
            throw NSError(domain: "Qlink", code: status, userInfo: [NSLocalizedDescriptionKey: err?.error ?? "获取安全挑战失败 (\(status))"])
        }
        return try JSONDecoder().decode(PowChallenge.self, from: data)
    }

    static func normalizeHttp(_ raw: String) -> String {
        let t = raw.trimmingCharacters(in: .whitespacesAndNewlines).trimmingCharacters(in: CharacterSet(charactersIn: "/"))
        if t.isEmpty { return defaultHubHttp }
        if t.hasPrefix("ws://") {
            return "http://" + t.dropFirst(5).replacingOccurrences(of: "/ws", with: "")
        }
        if t.hasPrefix("wss://") {
            return "https://" + t.dropFirst(6).replacingOccurrences(of: "/ws", with: "")
        }
        if t.hasPrefix("http://") || t.hasPrefix("https://") {
            return t
        }
        return "https://" + t
    }

    static func httpToWs(_ raw: String) -> String {
        let http = normalizeHttp(raw)
        if http.hasPrefix("https://") {
            return "wss://" + http.dropFirst(8) + "/ws"
        }
        return "ws://" + http.dropFirst(7) + "/ws"
    }

    private static func request<T: Decodable>(
        hubHttp: String,
        method: String,
        path: String,
        body: [String: Any]? = nil,
        token: String? = nil,
        extraHeaders: [String: String]? = nil,
        retriedCaptcha: Bool = false
    ) async throws -> T {
        let base = normalizeHttp(hubHttp)
        let startedAt = Date()
        guard let url = URL(string: base + path) else {
            DevTelemetry.logApi(method: method, path: path, status: 0, durationMs: 0, error: "invalid_url")
            throw NSError(domain: "Qlink", code: -1, userInfo: [NSLocalizedDescriptionKey: "无效的服务器地址"])
        }
        var req = URLRequest(url: url, timeoutInterval: 18)
        req.httpMethod = method
        req.cachePolicy = .reloadIgnoringLocalCacheData
        req.setValue("application/json", forHTTPHeaderField: "Accept")
        if let token, !token.isEmpty {
            req.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
        }
        if let extraHeaders {
            for (k, v) in extraHeaders {
                req.setValue(v, forHTTPHeaderField: k)
            }
        }
        if let body {
            req.setValue("application/json", forHTTPHeaderField: "Content-Type")
            req.httpBody = try JSONSerialization.data(withJSONObject: body)
        }
        var lastError: Error?
        for attempt in 0..<2 {
            do {
                let (data, response) = try await httpSession.data(for: req)
                let status = (response as? HTTPURLResponse)?.statusCode ?? 500
                let dur = UInt64(max(0, Date().timeIntervalSince(startedAt) * 1000))
                if status == 428 && !retriedCaptcha {
                    let payload = try? JSONDecoder().decode(ErrorPayload.self, from: data)
                    if payload?.challenge_mode == "pow" || payload?.code == "captcha_required" || payload?.challenge != nil {
                        DevTelemetry.logApi(method: method, path: "\(path):pow_challenge", status: 428, durationMs: dur, error: nil)
                        let challenge: PowChallenge
                        if let c = payload?.challenge {
                            challenge = c
                        } else {
                            challenge = try await fetchCaptchaChallenge(hubHttp: hubHttp)
                        }
                        let nonce = try await Task.detached(priority: .userInitiated) {
                            try solvePowChallenge(challenge)
                        }.value
                        var powHeaders = extraHeaders ?? [:]
                        powHeaders["X-Qlink-Pow-Id"] = challenge.challenge_id
                        powHeaders["X-Qlink-Pow-Prefix"] = challenge.prefix
                        powHeaders["X-Qlink-Pow-Difficulty"] = String(challenge.difficulty)
                        powHeaders["X-Qlink-Pow-Expires"] = String(challenge.expires_at)
                        powHeaders["X-Qlink-Pow-Sig"] = challenge.sig
                        powHeaders["X-Qlink-Pow-Nonce"] = nonce
                        return try await request(
                            hubHttp: hubHttp,
                            method: method,
                            path: path,
                            body: body,
                            token: token,
                            extraHeaders: powHeaders,
                            retriedCaptcha: true
                        )
                    }
                }
                if !(200...299).contains(status) {
                    let err = try? JSONDecoder().decode(ErrorPayload.self, from: data)
                    let msg = err?.error ?? "请求失败 (\(status))"
                    DevTelemetry.logApi(method: method, path: path, status: status, durationMs: dur, error: msg)
                    throw NSError(domain: "Qlink", code: status, userInfo: [NSLocalizedDescriptionKey: msg])
                }
                DevTelemetry.logApi(method: method, path: path, status: status, durationMs: dur, error: nil)
                return try JSONDecoder().decode(T.self, from: data)
            } catch let e as URLError {
                if e.code == .cancelled {
                    throw CancellationError()
                }
                let retryable = attempt == 0 && (e.code == .timedOut || e.code == .networkConnectionLost || e.code == .cannotConnectToHost)
                if retryable {
                    try? await Task.sleep(nanoseconds: 400_000_000)
                    continue
                }
                let zh: String
                switch e.code {
                case .timedOut: zh = "连接超时，请检查网络或稍后重试"
                case .notConnectedToInternet: zh = "当前无网络连接"
                case .cannotFindHost, .cannotConnectToHost: zh = "无法连接服务器，请检查服务器地址"
                default: zh = "网络请求失败"
                }
                lastError = NSError(domain: "Qlink", code: e.errorCode, userInfo: [NSLocalizedDescriptionKey: zh])
                break
            } catch {
                lastError = error
                break
            }
        }
        let dur = UInt64(max(0, Date().timeIntervalSince(startedAt) * 1000))
        DevTelemetry.logApi(method: method, path: path, status: 0, durationMs: dur, error: lastError?.localizedDescription ?? "network_error")
        throw lastError ?? NSError(domain: "Qlink", code: -1, userInfo: [NSLocalizedDescriptionKey: "网络请求失败"])
    }

    static func health(hubHttp: String) async throws -> HubHealth {
        let start = Date()
        var res: HubHealth = try await request(hubHttp: hubHttp, method: "GET", path: "/health")
        res.latencyMs = max(1, Int(Date().timeIntervalSince(start) * 1000))
        return res
    }

    static func sendCode(
        hubHttp: String,
        identifier: String,
        channel: String? = nil,
        purpose: String = "login"
    ) async throws -> SendCodeResult {
        var body: [String: Any] = [
            "account": identifier.trimmingCharacters(in: .whitespacesAndNewlines),
            "purpose": purpose
        ]
        if let channel { body["channel"] = channel }
        return try await request(hubHttp: hubHttp, method: "POST", path: "/api/auth/send-code", body: body)
    }

    static func loginCode(
        hubHttp: String,
        identifier: String,
        code: String,
        channel: String? = nil,
        totpCode: String? = nil
    ) async throws -> (String, AccountUser) {
        var body: [String: Any] = [
            "account": identifier.trimmingCharacters(in: .whitespacesAndNewlines),
            "code": code.trimmingCharacters(in: .whitespacesAndNewlines)
        ]
        if let channel { body["channel"] = channel }
        if let tc = totpCode?.trimmingCharacters(in: .whitespacesAndNewlines), !tc.isEmpty {
            body["totp_code"] = tc
        }
        let res: AuthPayload = try await request(hubHttp: hubHttp, method: "POST", path: "/api/auth/login-code", body: body)
        return (res.token, res.user)
    }

    static func resetPassword(
        hubHttp: String,
        identifier: String,
        code: String,
        newPassword: String,
        totpCode: String? = nil
    ) async throws -> (String, AccountUser) {
        var body: [String: Any] = [
            "account": identifier.trimmingCharacters(in: .whitespacesAndNewlines),
            "code": code.trimmingCharacters(in: .whitespacesAndNewlines),
            "new_password": newPassword
        ]
        if let tc = totpCode?.trimmingCharacters(in: .whitespacesAndNewlines), !tc.isEmpty {
            body["totp_code"] = tc
        }
        let res: AuthPayload = try await request(
            hubHttp: hubHttp,
            method: "POST",
            path: "/api/auth/reset-password",
            body: body
        )
        return (res.token, res.user)
    }

    static func login(
        hubHttp: String,
        username: String,
        password: String,
        totpCode: String? = nil
    ) async throws -> (String, AccountUser) {
        var body: [String: Any] = [
            "username": username.trimmingCharacters(in: .whitespacesAndNewlines),
            "password": password
        ]
        if let tc = totpCode?.trimmingCharacters(in: .whitespacesAndNewlines), !tc.isEmpty {
            body["totp_code"] = tc
        }
        let res: AuthPayload = try await request(
            hubHttp: hubHttp, method: "POST", path: "/api/auth/login",
            body: body
        )
        return (res.token, res.user)
    }

    static func register(
        hubHttp: String,
        username: String,
        password: String,
        displayName: String,
        code: String? = nil,
        channel: String? = nil
    ) async throws -> (String, AccountUser) {
        var body: [String: Any] = ["username": username.trimmingCharacters(in: .whitespacesAndNewlines), "password": password]
        if !displayName.isEmpty { body["display_name"] = displayName }
        if let code {
            let trimmedCode = code.trimmingCharacters(in: .whitespacesAndNewlines)
            if !trimmedCode.isEmpty { body["code"] = trimmedCode }
        }
        if let channel, !channel.isEmpty { body["channel"] = channel }
        let res: AuthPayload = try await request(
            hubHttp: hubHttp, method: "POST", path: "/api/auth/register", body: body
        )
        return (res.token, res.user)
    }

    static func me(hubHttp: String, token: String) async throws -> AccountUser {
        let res: UserPayload = try await request(hubHttp: hubHttp, method: "GET", path: "/api/auth/me", token: token)
        return res.user
    }

    static func updateProfile(
        hubHttp: String,
        token: String,
        displayName: String,
        bio: String? = nil,
        avatar: String? = nil
    ) async throws -> AccountUser {
        var body: [String: Any] = ["display_name": displayName.trimmingCharacters(in: .whitespacesAndNewlines)]
        if let bio { body["bio"] = bio.trimmingCharacters(in: .whitespacesAndNewlines) }
        if let avatar { body["avatar"] = avatar.trimmingCharacters(in: .whitespacesAndNewlines) }
        let res: UserPayload = try await request(
            hubHttp: hubHttp,
            method: "POST",
            path: "/api/account/profile",
            body: body,
            token: token
        )
        return res.user
    }

    static func totpSetup(hubHttp: String, token: String) async throws -> TotpSetupResult {
        try await request(
            hubHttp: hubHttp,
            method: "POST",
            path: "/api/account/2fa/setup",
            body: [:],
            token: token
        )
    }

    static func totpConfirm(hubHttp: String, token: String, code: String) async throws -> [String] {
        struct Resp: Decodable {
            let ok: Bool?
            let totp_enabled: Bool?
            let recovery_codes: [String]?
            let recovery_codes_remaining: Int?
        }
        let res: Resp = try await request(
            hubHttp: hubHttp,
            method: "POST",
            path: "/api/account/2fa/confirm",
            body: ["code": code.trimmingCharacters(in: .whitespacesAndNewlines)],
            token: token
        )
        return res.recovery_codes ?? []
    }

    static func totpDisable(hubHttp: String, token: String, code: String) async throws {
        struct Resp: Decodable {
            let ok: Bool?
            let totp_enabled: Bool?
        }
        let _: Resp = try await request(
            hubHttp: hubHttp,
            method: "POST",
            path: "/api/account/2fa/disable",
            body: ["code": code.trimmingCharacters(in: .whitespacesAndNewlines)],
            token: token
        )
    }

    static func totpRegenerateRecoveryCodes(hubHttp: String, token: String, code: String) async throws -> [String] {
        struct Resp: Decodable {
            let ok: Bool?
            let recovery_codes: [String]?
            let recovery_codes_remaining: Int?
        }
        let res: Resp = try await request(
            hubHttp: hubHttp,
            method: "POST",
            path: "/api/account/2fa/recovery-codes",
            body: ["code": code.trimmingCharacters(in: .whitespacesAndNewlines)],
            token: token
        )
        return res.recovery_codes ?? []
    }

    static func changePassword(
        hubHttp: String,
        token: String,
        currentPassword: String,
        newPassword: String
    ) async throws -> (String, AccountUser) {
        let res: AuthPayload = try await request(
            hubHttp: hubHttp,
            method: "POST",
            path: "/api/account/password",
            body: ["current_password": currentPassword, "new_password": newPassword],
            token: token
        )
        return (res.token, res.user)
    }

    static func sendBindCode(hubHttp: String, token: String, target: String, channel: String) async throws -> SendCodeResult {
        try await request(
            hubHttp: hubHttp,
            method: "POST",
            path: "/api/account/send-bind-code",
            body: ["target": target.trimmingCharacters(in: .whitespacesAndNewlines), "channel": channel],
            token: token
        )
    }

    static func verifyBind(hubHttp: String, token: String, target: String, code: String, channel: String) async throws -> AccountUser {
        let res: UserPayload = try await request(
            hubHttp: hubHttp,
            method: "POST",
            path: "/api/account/verify-bind",
            body: [
                "target": target.trimmingCharacters(in: .whitespacesAndNewlines),
                "code": code.trimmingCharacters(in: .whitespacesAndNewlines),
                "channel": channel
            ],
            token: token
        )
        return res.user
    }

    static func logoutAll(hubHttp: String, token: String) async throws {
        struct OkResp: Decodable { let ok: Bool? }
        let _: OkResp = try await request(hubHttp: hubHttp, method: "POST", path: "/api/auth/logout-all", token: token)
    }

    static func listSessions(hubHttp: String, token: String) async throws -> [AccountSession] {
        struct Resp: Decodable {
            let sessions: [AccountSession]
        }
        let res: Resp = try await request(
            hubHttp: hubHttp,
            method: "GET",
            path: "/api/account/sessions",
            token: token
        )
        return res.sessions
    }

    @discardableResult
    static func revokeSession(hubHttp: String, token: String, sessionId: String) async throws -> Bool {
        struct Resp: Decodable {
            let ok: Bool?
            let revoked: Bool?
        }
        let encoded = encodePathSegment(sessionId)
        let res: Resp = try await request(
            hubHttp: hubHttp,
            method: "DELETE",
            path: "/api/account/sessions/\(encoded)",
            token: token
        )
        return res.revoked ?? res.ok ?? true
    }

    static func extractQrId(_ raw: String) -> String {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        if let range = trimmed.range(of: "id=", options: .caseInsensitive) {
            let after = trimmed[range.upperBound...]
            let val = after.split(whereSeparator: { $0 == "&" || $0 == "#" || $0.isWhitespace }).first.map(String.init) ?? String(after)
            let cleaned = val.trimmingCharacters(in: .whitespacesAndNewlines)
            if !cleaned.isEmpty { return cleaned }
        }
        let lower = trimmed.lowercased()
        if lower.hasPrefix("qlink://qr-login/") {
            let rest = String(trimmed.dropFirst("qlink://qr-login/".count))
            let val = rest.split(whereSeparator: { $0 == "?" || $0 == "#" || $0 == "/" || $0.isWhitespace }).first.map(String.init) ?? rest
            let cleaned = val.trimmingCharacters(in: .whitespacesAndNewlines)
            if !cleaned.isEmpty { return cleaned }
        }
        return trimmed
    }

    /// Strictly validates whether a scanned QR payload is a genuine Qlink desktop login QR code,
    /// allowing multi-QR camera frames to ignore unrelated codes (WeChat, Alipay, URLs, Wi-Fi, etc.).
    static func isValidQlinkLoginQr(_ raw: String) -> Bool {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        let lower = trimmed.lowercased()
        let matchesScheme = lower.hasPrefix("qlink://qr-login?")
            || lower.hasPrefix("qlink://qr-login/")
            || (lower.contains("qlink") && lower.contains("qr-login") && lower.contains("id="))
        guard matchesScheme else { return false }
        let id = extractQrId(trimmed)
        guard id.count >= 8 && id.count <= 128 else { return false }
        return id.unicodeScalars.allSatisfy { s in
            (s.value >= 48 && s.value <= 57)   // 0-9
                || (s.value >= 65 && s.value <= 90)  // A-Z
                || (s.value >= 97 && s.value <= 122) // a-z
                || s == "-" || s == "_"
        }
    }

    static func qrCreate(hubHttp: String, deviceName: String, osName: String = "iPadOS") async throws -> QrCreateResult {
        try await request(
            hubHttp: hubHttp, method: "POST", path: "/api/auth/qr/create",
            body: ["device_name": deviceName, "os_name": osName]
        )
    }

    static func qrStatus(hubHttp: String, qrId: String, pollSecret: String) async throws -> QrStatusResult {
        let qid = encodePathSegment(qrId)
        let sec = encodePathSegment(pollSecret)
        return try await request(
            hubHttp: hubHttp, method: "GET", path: "/api/auth/qr/status?qr_id=\(qid)&poll_secret=\(sec)"
        )
    }

    static func qrScan(hubHttp: String, token: String, qrRaw: String) async throws -> QrScanInfo {
        try await request(
            hubHttp: hubHttp, method: "POST", path: "/api/auth/qr/scan",
            body: ["qr_id": extractQrId(qrRaw)],
            token: token
        )
    }

    static func qrConfirm(hubHttp: String, token: String, qrId: String) async throws {
        struct OkResp: Decodable { let ok: Bool? }
        let _: OkResp = try await request(
            hubHttp: hubHttp, method: "POST", path: "/api/auth/qr/confirm",
            body: ["qr_id": extractQrId(qrId)],
            token: token
        )
    }

    static func qrCancel(hubHttp: String, token: String, qrId: String) async {
        struct OkResp: Decodable { let ok: Bool? }
        let _: OkResp? = try? await request(
            hubHttp: hubHttp, method: "POST", path: "/api/auth/qr/cancel",
            body: ["qr_id": extractQrId(qrId)],
            token: token
        )
    }

    @discardableResult
    static func bindDevice(
        hubHttp: String,
        token: String,
        deviceId: String,
        hostname: String,
        pop: (publicKeyHex: String, timestamp: UInt64, signatureHex: String)?,
        hardware: [String: Any]? = nil,
        osName: String? = nil,
        allowControl: Bool? = nil,
        alias: String? = nil,
        macAddress: String? = nil,
        wallpaperB64: String? = nil,
        installedApps: [InstalledDesktopApp]? = nil
    ) async -> Bool {
        struct Empty: Decodable {}
        #if os(macOS)
        let resolvedOs = osName ?? "macos"
        let resolvedAllowControl = allowControl ?? true
        #else
        let resolvedOs = osName ?? "ios"
        let resolvedAllowControl = allowControl ?? false
        #endif
        var body: [String: Any] = [
            "device_id": deviceId,
            "hostname": hostname,
            "os_name": resolvedOs,
            "allow_control": resolvedAllowControl
        ]
        if let pop {
            body["public_key_hex"] = pop.publicKeyHex
            body["bind_timestamp"] = pop.timestamp
            body["bind_signature_hex"] = pop.signatureHex
        }
        if let alias, !alias.isEmpty {
            body["alias"] = alias
        }
        if let macAddress {
            let trimmedMac = macAddress.trimmingCharacters(in: .whitespacesAndNewlines)
            if !trimmedMac.isEmpty {
                body["mac_address"] = trimmedMac
            }
        }
        if let wallpaperB64, !wallpaperB64.isEmpty {
            body["wallpaper_b64"] = wallpaperB64
        }
        if let hardware, !hardware.isEmpty {
            body["hardware"] = hardware
        }
        if let installedApps {
            body["installed_apps"] = installedApps.map { app -> [String: Any] in
                var item: [String: Any] = ["name": app.name, "target": app.target]
                if let icon = app.icon, !icon.isEmpty {
                    item["icon"] = icon
                }
                return item
            }
        }
        do {
            let _: Empty = try await request(
                hubHttp: hubHttp, method: "POST", path: "/api/devices/bind",
                body: body,
                token: token
            )
            return true
        } catch {
            return false
        }
    }

    enum HeartbeatOutcome {
        case ok
        case deviceMissing
        case unsupportedRoute
        case transientError
    }

    @discardableResult
    static func heartbeatDevice(
        hubHttp: String,
        token: String,
        deviceId: String,
        online: Bool,
        hardware: [String: Any]? = nil,
        macAddress: String? = nil,
        wallpaperB64: String? = nil,
        installedApps: [InstalledDesktopApp]? = nil
    ) async -> HeartbeatOutcome {
        struct Empty: Decodable {}
        var body: [String: Any] = [
            "device_id": deviceId,
            "online": online
        ]
        if let hardware, !hardware.isEmpty {
            body["hardware"] = hardware
        }
        if let macAddress {
            let trimmedMac = macAddress.trimmingCharacters(in: .whitespacesAndNewlines)
            if !trimmedMac.isEmpty {
                body["mac_address"] = trimmedMac
            }
        }
        if let wallpaperB64, !wallpaperB64.isEmpty {
            body["wallpaper_b64"] = wallpaperB64
        }
        if let installedApps {
            body["installed_apps"] = installedApps.map { app -> [String: Any] in
                var item: [String: Any] = ["name": app.name, "target": app.target]
                if let icon = app.icon, !icon.isEmpty {
                    item["icon"] = icon
                }
                return item
            }
        }
        do {
            let _: Empty = try await request(
                hubHttp: hubHttp, method: "POST", path: "/api/devices/heartbeat",
                body: body,
                token: token
            )
            return .ok
        } catch let err as NSError where err.code == 404 {
            if err.localizedDescription.contains("设备") {
                return .deviceMissing
            }
            return .unsupportedRoute
        } catch {
            return .transientError
        }
    }

    private static func encodePathSegment(_ raw: String) -> String {
        var allowed = CharacterSet.urlPathAllowed
        allowed.remove(charactersIn: "/?#&=%+")
        return raw.addingPercentEncoding(withAllowedCharacters: allowed) ?? raw
    }

    static func updateDevice(
        hubHttp: String,
        token: String,
        deviceId: String,
        isFavorite: Bool? = nil,
        alias: String? = nil,
        macAddress: String? = nil,
        allowControl: Bool? = nil
    ) async throws {
        struct Empty: Decodable {}
        var body: [String: Any] = [:]
        if let isFavorite { body["is_favorite"] = isFavorite }
        if let alias { body["alias"] = alias }
        if let macAddress { body["mac_address"] = macAddress.trimmingCharacters(in: .whitespacesAndNewlines) }
        if let allowControl { body["allow_control"] = allowControl }
        let encoded = encodePathSegment(deviceId)
        let _: Empty = try await request(
            hubHttp: hubHttp, method: "POST", path: "/api/devices/\(encoded)",
            body: body,
            token: token
        )
    }

    static func unbindDevice(hubHttp: String, token: String, deviceId: String) async throws {
        struct UnbindResp: Decodable {
            let ok: Bool?
            let removed: Bool?
        }
        let encoded = encodePathSegment(deviceId)
        do {
            let _: UnbindResp = try await request(
                hubHttp: hubHttp, method: "DELETE", path: "/api/devices/\(encoded)",
                token: token
            )
        } catch {
            // Fallback to POST /api/devices/:id/unbind when an intermediary/proxy rejects HTTP DELETE
            let _: UnbindResp = try await request(
                hubHttp: hubHttp, method: "POST", path: "/api/devices/\(encoded)/unbind",
                body: [:],
                token: token
            )
        }
    }

    private static let devicesCacheLock = NSLock()
    private static var devicesEtagCache: [String: (etag: String, devices: [AccountDevice])] = [:]
    private static var deviceAssetsCache: [String: (hash: String, wallpaper: String?, apps: [InstalledDesktopApp]?)] = [:]

    private static func fetchDeviceAssets(hubHttp: String, token: String, deviceId: String) async -> (hash: String, wallpaper: String?, apps: [InstalledDesktopApp]?)? {
        let encoded = encodePathSegment(deviceId)
        guard let res: DeviceAssetsPayload = try? await request(
            hubHttp: hubHttp,
            method: "GET",
            path: "/api/devices/\(encoded)/assets",
            token: token
        ) else {
            return nil
        }
        let entry = (hash: res.assets_hash, wallpaper: res.wallpaper_b64, apps: res.installed_apps)
        if !res.assets_hash.isEmpty {
            devicesCacheLock.lock()
            deviceAssetsCache[deviceId] = entry
            devicesCacheLock.unlock()
        }
        return entry
    }

    static func listMyDevices(hubHttp: String, token: String) async throws -> [AccountDevice] {
        let base = normalizeHttp(hubHttp)
        let path = "/api/devices/mine?lite=1"
        guard let url = URL(string: base + path) else {
            throw NSError(domain: "Qlink", code: -1, userInfo: [NSLocalizedDescriptionKey: "无效的服务器地址"])
        }
        let cacheKey = "\(base)|\(token)"
        devicesCacheLock.lock()
        let cached = devicesEtagCache[cacheKey]
        devicesCacheLock.unlock()

        var req = URLRequest(url: url, timeoutInterval: 18)
        req.httpMethod = "GET"
        req.cachePolicy = .reloadIgnoringLocalCacheData
        req.setValue("application/json", forHTTPHeaderField: "Accept")
        if !token.isEmpty {
            req.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
        }
        if let etag = cached?.etag, !etag.isEmpty {
            req.setValue(etag, forHTTPHeaderField: "If-None-Match")
        }

        let (data, response) = try await httpSession.data(for: req)
        let httpResp = response as? HTTPURLResponse
        let status = httpResp?.statusCode ?? 500
        if status == 304, let cached {
            return cached.devices
        }
        guard (200...299).contains(status) else {
            let err = try? JSONDecoder().decode(ErrorPayload.self, from: data)
            throw NSError(domain: "Qlink", code: status, userInfo: [NSLocalizedDescriptionKey: err?.error ?? "请求失败 (\(status))"])
        }
        let res = try JSONDecoder().decode(MyDevicesPayload.self, from: data)
        var hydrated: [AccountDevice] = []
        hydrated.reserveCapacity(res.devices.count)
        for dev in res.devices {
            let hash = (dev.assets_hash ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
            if hash.isEmpty {
                hydrated.append(dev)
                continue
            }
            devicesCacheLock.lock()
            let hit = deviceAssetsCache[dev.device_id]
            devicesCacheLock.unlock()
            let assets: (hash: String, wallpaper: String?, apps: [InstalledDesktopApp]?)?
            if let hit, hit.hash == hash {
                assets = hit
            } else {
                assets = await fetchDeviceAssets(hubHttp: hubHttp, token: token, deviceId: dev.device_id)
            }
            if let assets {
                hydrated.append(AccountDevice(
                    device_id: dev.device_id,
                    short_id: dev.short_id,
                    hostname: dev.hostname,
                    os_name: dev.os_name,
                    alias: dev.alias,
                    allow_control: dev.allow_control,
                    is_favorite: dev.is_favorite,
                    online: dev.online,
                    host_online: dev.host_online,
                    in_control: dev.in_control,
                    controlled_by_id: dev.controlled_by_id,
                    controlled_by_name: dev.controlled_by_name,
                    control_since_ms: dev.control_since_ms,
                    wallpaper_b64: (assets.wallpaper?.isEmpty == false) ? assets.wallpaper : dev.wallpaper_b64,
                    hardware: dev.hardware,
                    installed_apps: (assets.apps?.isEmpty == false) ? assets.apps : dev.installed_apps,
                    mac_address: dev.mac_address,
                    bound_at_ms: dev.bound_at_ms,
                    last_seen_ms: dev.last_seen_ms,
                    assets_hash: dev.assets_hash
                ))
            } else {
                hydrated.append(dev)
            }
        }
        let sorted = hydrated.sorted {
            if $0.online != $1.online { return $0.online }
            return ($0.is_favorite ?? false) && !($1.is_favorite ?? false)
        }
        if let nextEtag = httpResp?.value(forHTTPHeaderField: "ETag"), !nextEtag.isEmpty {
            devicesCacheLock.lock()
            devicesEtagCache[cacheKey] = (etag: nextEtag, devices: sorted)
            devicesCacheLock.unlock()
        }
        return sorted
    }

    struct ControlNudgeItem: Codable, Identifiable, Equatable {
        let id: String
        let from_device_id: String
        let from_name: String
        let created_at_ms: Int64
        var message: String? = nil
    }

    struct ControlSessionResult: Codable, Equatable {
        let ok: Bool?
        let in_control: Bool?
        let busy: Bool?
        let controlled_by_id: String?
        let controlled_by_name: String?
        let error: String?
        let nudges: [ControlNudgeItem]?
        var active_target_id: String? = nil
        var chaining_blocked: Bool? = nil
    }

    struct NudgeDeviceResult: Codable {
        let ok: Bool?
        let free: Bool?
        let controlled_by_name: String?
        let message: String?
        let error: String?
    }

    static func controlSession(
        hubHttp: String,
        token: String,
        targetDeviceId: String,
        action: String,
        controllerDeviceId: String,
        controllerName: String
    ) async -> ControlSessionResult? {
        let base = normalizeHttp(hubHttp)
        let encoded = encodePathSegment(targetDeviceId)
        guard let url = URL(string: "\(base)/api/devices/\(encoded)/control-session") else { return nil }
        var req = URLRequest(url: url)
        req.httpMethod = "POST"
        req.timeoutInterval = 8
        req.setValue("application/json", forHTTPHeaderField: "Content-Type")
        if !token.isEmpty {
            req.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
        }
        let payload: [String: Any] = [
            "action": action,
            "controller_device_id": controllerDeviceId,
            "controller_name": controllerName,
        ]
        req.httpBody = try? JSONSerialization.data(withJSONObject: payload)
        guard let (data, resp) = try? await httpSession.data(for: req),
              let http = resp as? HTTPURLResponse else { return nil }
        let decoded = try? JSONDecoder().decode(ControlSessionResult.self, from: data)
        if http.statusCode == 409 {
            return ControlSessionResult(
                ok: false,
                in_control: decoded?.in_control ?? true,
                busy: true,
                controlled_by_id: decoded?.controlled_by_id,
                controlled_by_name: decoded?.controlled_by_name,
                error: decoded?.error,
                nudges: decoded?.nudges,
                active_target_id: decoded?.active_target_id,
                chaining_blocked: decoded?.chaining_blocked
            )
        }
        return decoded
    }

    static func nudgeDevice(
        hubHttp: String,
        token: String,
        targetDeviceId: String,
        fromDeviceId: String,
        fromName: String
    ) async throws -> NudgeDeviceResult {
        let encoded = encodePathSegment(targetDeviceId)
        return try await request(
            hubHttp: hubHttp,
            method: "POST",
            path: "/api/devices/\(encoded)/nudge",
            body: [
                "from_device_id": fromDeviceId,
                "from_name": fromName,
            ],
            token: token
        )
    }

    private struct PowerDeviceResp: Codable {
        let ok: Bool?
        let message: String?
        let error: String?
    }

    static func powerDevice(
        hubHttp: String,
        token: String,
        targetDeviceId: String,
        action: String,
        fromDeviceId: String = ""
    ) async throws -> String {
        let encoded = encodePathSegment(targetDeviceId)
        let res: PowerDeviceResp = try await request(
            hubHttp: hubHttp,
            method: "POST",
            path: "/api/devices/\(encoded)/power",
            body: [
                "action": action,
                "from_device_id": fromDeviceId,
            ],
            token: token
        )
        return res.message ?? (action == "reboot" ? "已下发重启指令" : "已下发关机指令")
    }

    struct RelayPolicyResult: Codable {
        let ok: Bool?
        let allow_pure_relay: Bool
        let allow_cf_relay: Bool
    }

    private struct RelayPolicyResp: Codable {
        let ok: Bool?
        let allow_pure_relay: Bool?
        let allow_cf_relay: Bool?
    }

    static func setRelayPolicy(
        hubHttp: String,
        token: String,
        allowPureRelay: Bool? = nil,
        allowCfRelay: Bool? = nil
    ) async throws -> RelayPolicyResult {
        var body: [String: Any] = [:]
        if let allowPureRelay { body["allow_pure_relay"] = allowPureRelay }
        if let allowCfRelay { body["allow_cf_relay"] = allowCfRelay }
        let res: RelayPolicyResp = try await request(
            hubHttp: hubHttp,
            method: "POST",
            path: "/api/admin/relay-policy",
            body: body,
            token: token
        )
        return RelayPolicyResult(
            ok: res.ok,
            allow_pure_relay: res.allow_pure_relay ?? allowPureRelay ?? false,
            allow_cf_relay: res.allow_cf_relay ?? allowCfRelay ?? false
        )
    }
}
