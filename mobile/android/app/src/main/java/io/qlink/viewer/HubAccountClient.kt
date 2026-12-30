package io.qlink.viewer

import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import org.json.JSONObject
import java.io.BufferedReader
import java.io.InputStreamReader
import java.io.OutputStreamWriter
import java.net.ConnectException
import java.net.HttpURLConnection
import java.net.SocketTimeoutException
import java.net.URL
import java.net.UnknownHostException
import javax.net.ssl.SSLException

private val RAW_IP_PORT_REGEX = Regex("""\b\d{1,3}(?:\.\d{1,3}){3}(?::\d+)?\b""")

fun sanitizeNetworkErrorMessage(err: Throwable?, fallback: String = "网络连接不稳定，正在重试..."): String {
    if (err == null) return fallback
    val root = err.cause ?: err
    if (err is HubHttpException) {
        val msg = err.message?.trim().orEmpty()
        if (msg.isNotEmpty() && !looksLikeRawNetworkException(msg)) {
            return msg
        }
        return if (err.statusCode in 500..599) "服务器暂时不可用，请稍后重试" else fallback
    }
    if (err is SocketTimeoutException || root is SocketTimeoutException) {
        return "连接超时，请检查网络或稍后重试"
    }
    if (err is UnknownHostException || root is UnknownHostException ||
        err is ConnectException || root is ConnectException
    ) {
        return "无法连接服务器，请检查当前网络"
    }
    if (err is SSLException || root is SSLException) {
        return "网络连接不稳定，正在重试..."
    }
    val raw = err.message?.trim().orEmpty()
    if (raw.isEmpty()) return fallback
    if (looksLikeRawNetworkException(raw)) {
        val low = raw.lowercase()
        return when {
            low.contains("timed out") || low.contains("timeout") || low.contains("etimedout") ->
                "连接超时，请检查网络或稍后重试"
            low.contains("failed to connect") ||
                low.contains("unable to resolve") ||
                low.contains("unknownhost") ||
                low.contains("connection refused") ||
                low.contains("econnrefused") ||
                low.contains("network is unreachable") ||
                low.contains("enetunreach") ||
                low.contains("no route to host") ->
                "无法连接服务器，请检查当前网络"
            else -> "网络连接不稳定，正在重试..."
        }
    }
    return raw
}

private fun looksLikeRawNetworkException(msg: String): Boolean {
    if (RAW_IP_PORT_REGEX.containsMatchIn(msg)) return true
    val low = msg.lowercase()
    return low.contains("failed to connect") ||
        low.contains("connection refused") ||
        low.contains("connection reset") ||
        low.contains("software caused connection abort") ||
        low.contains("network is unreachable") ||
        low.contains("no route to host") ||
        low.contains("unable to resolve host") ||
        low.contains("broken pipe") ||
        low.contains("unexpected end of stream") ||
        low.contains("timed out") ||
        low.contains("econnrefused") ||
        low.contains("econnreset") ||
        low.contains("enetunreach") ||
        low.contains("etimedout") ||
        low.contains("java.net.") ||
        low.contains("javax.net.") ||
        low.contains("socketexception") ||
        low.contains("sslexception") ||
        low.contains("sslhandshake") ||
        low.contains("eofexception") ||
        low.contains("certpath") ||
        low.contains("trust anchor") ||
        low.contains("cleartext")
}

data class InstalledDesktopApp(
    val name: String,
    val target: String,
    val icon: String = "",
)

data class AccountUser(
    val id: String,
    val username: String,
    val displayName: String,
    val email: String = "",
    val emailVerified: Boolean = false,
    val phone: String = "",
    val phoneVerified: Boolean = false,
    val isAdmin: Boolean = false,
    val bio: String = "",
    val avatar: String = "",
    val totpEnabled: Boolean = false,
    val hasPassword: Boolean = true,
    val recoveryCodesRemaining: Int = 0,
) {
    val isAdminAccount: Boolean
        get() = isAdmin ||
            username.trim().equals("3347567186@qq.com", ignoreCase = true) ||
            email.trim().equals("3347567186@qq.com", ignoreCase = true)
}

data class HubHealth(
    val status: String,
    val onlineHosts: Int,
    val smsOtpEnabled: Boolean,
    val emailOtpEnabled: Boolean,
    val wechatEnabled: Boolean,
    val allowPureRelay: Boolean = false,
    val allowCfRelay: Boolean = false,
    val latencyMs: Long,
)

data class RelayPolicyResult(
    val allowPureRelay: Boolean,
    val allowCfRelay: Boolean,
)

data class DeviceHardware(
    val cpu: String = "",
    val gpu: String = "",
    val ramGb: Int = 0,
    val osVersion: String = "",
    val screen: String = "",
    val lanIp: String = "",
)

data class AccountDevice(
    val deviceId: String,
    val shortId: String,
    val hostname: String,
    val osName: String,
    val alias: String,
    val allowControl: Boolean,
    val isFavorite: Boolean,
    val online: Boolean,
    val hostOnline: Boolean = false,
    val inControl: Boolean = false,
    val controlledById: String = "",
    val controlledByName: String = "",
    val controlSinceMs: Long = 0L,
    val wallpaperB64: String = "",
    val hardware: DeviceHardware? = null,
    val installedApps: List<InstalledDesktopApp> = emptyList(),
) {
    val label: String get() = alias.ifBlank { hostname }
    val controllerLabel: String get() = controlledByName.ifBlank { "另一台设备" }
    fun isControlledByOther(localDeviceId: String): Boolean =
        online && inControl && controlledById.isNotBlank() && controlledById != localDeviceId
    val formattedShortId: String
        get() {
            val d = shortId.filter { it.isDigit() }
            return if (d.length == 9) "${d.substring(0, 3)} ${d.substring(3, 6)} ${d.substring(6, 9)}" else shortId.ifBlank { deviceId }
        }
}

data class ControlNudgeItem(
    val id: String,
    val fromDeviceId: String,
    val fromName: String,
    val createdAtMs: Long,
)

data class ControlSessionResult(
    val ok: Boolean,
    val busy: Boolean = false,
    val controlledById: String = "",
    val controlledByName: String = "",
    val error: String = "",
    val nudges: List<ControlNudgeItem> = emptyList(),
)

data class NudgeDeviceResult(
    val ok: Boolean,
    val free: Boolean = false,
    val controlledByName: String = "",
    val message: String = "",
)

data class SendCodeResult(
    val ok: Boolean,
    val channel: String,
    val maskedTarget: String,
    val expiresIn: Int,
)

data class QrScanInfo(
    val qrId: String,
    val deviceName: String,
    val osName: String,
)

data class TotpSetupResult(
    val secret: String,
    val otpauthUri: String,
)

data class TotpRecoveryResult(
    val recoveryCodes: List<String>,
    val recoveryCodesRemaining: Int,
)

class HubHttpException(val statusCode: Int, message: String) : RuntimeException(message)

object HubAccountClient {
    const val DEFAULT_HUB_HTTP = "https://8.156.41.13"

    fun extractQrId(raw: String): String {
        val trimmed = raw.trim()
        if (trimmed.isEmpty()) return ""
        val lower = trimmed.lowercase()
        val idKey = "id="
        val idIdx = lower.indexOf(idKey)
        if (idIdx >= 0) {
            val rest = trimmed.substring(idIdx + idKey.length)
            val end = rest.indexOfFirst { it == '&' || it == '#' || it.isWhitespace() }
            val candidate = if (end >= 0) rest.substring(0, end) else rest
            if (candidate.isNotBlank()) return candidate.trim()
        }
        val slashPrefix = "qlink://qr-login/"
        if (lower.startsWith(slashPrefix)) {
            val rest = trimmed.substring(slashPrefix.length)
            val end = rest.indexOfFirst { it == '?' || it == '#' || it == '/' || it.isWhitespace() }
            val candidate = if (end >= 0) rest.substring(0, end) else rest
            if (candidate.isNotBlank()) return candidate.trim()
        }
        return trimmed
    }

    fun isValidQlinkLoginQr(raw: String): Boolean {
        val trimmed = raw.trim()
        val lower = trimmed.lowercase()
        val matchesScheme = lower.startsWith("qlink://qr-login?") ||
            lower.startsWith("qlink://qr-login/") ||
            (lower.contains("qlink") && lower.contains("qr-login") && lower.contains("id="))
        if (!matchesScheme) return false
        val id = extractQrId(trimmed)
        if (id.length !in 8..128) return false
        return id.all { it.isLetterOrDigit() || it == '-' || it == '_' }
    }

    fun normalizeHttp(raw: String): String {
        val t = raw.trim().trimEnd('/')
        return when {
            t.isEmpty() -> DEFAULT_HUB_HTTP
            t.startsWith("ws://") -> "http://${t.removePrefix("ws://").removeSuffix("/ws")}"
            t.startsWith("wss://") -> "https://${t.removePrefix("wss://").removeSuffix("/ws")}"
            t.startsWith("http://") || t.startsWith("https://") -> t
            else -> "https://$t"
        }
    }

    fun httpToWs(raw: String): String {
        val http = normalizeHttp(raw)
        return when {
            http.startsWith("https://") -> "wss://${http.removePrefix("https://")}/ws"
            else -> "ws://${http.removePrefix("http://")}/ws"
        }
    }

    private suspend fun request(
        hubHttp: String,
        method: String,
        path: String,
        body: JSONObject? = null,
        token: String? = null,
    ): JSONObject = withContext(Dispatchers.IO) {
        val base = normalizeHttp(hubHttp)
        val startedAt = System.currentTimeMillis()
        var lastError: Throwable? = null
        for (attempt in 0 until 2) {
            val conn = try {
                URL("$base$path").openConnection() as HttpURLConnection
            } catch (_: Exception) {
                DevTelemetry.logApi(method, path, 0, System.currentTimeMillis() - startedAt, "invalid_url")
                throw RuntimeException("无效的服务器地址")
            }
            try {
                conn.requestMethod = method
                conn.connectTimeout = 12_000
                conn.readTimeout = 18_000
                conn.setRequestProperty("Accept", "application/json")
                if (!token.isNullOrBlank()) {
                    conn.setRequestProperty("Authorization", "Bearer $token")
                }
                if (body != null) {
                    conn.setRequestProperty("Content-Type", "application/json; charset=utf-8")
                    conn.doOutput = true
                    OutputStreamWriter(conn.outputStream, Charsets.UTF_8).use { it.write(body.toString()) }
                }
                val code = conn.responseCode
                val stream = if (code in 200..299) conn.inputStream else conn.errorStream
                val text = stream?.let { s -> BufferedReader(InputStreamReader(s, Charsets.UTF_8)).use { it.readText() } } ?: "{}"
                val json = runCatching { JSONObject(text) }.getOrDefault(JSONObject())
                if (code !in 200..299) {
                    val errMsg = json.optString("error", "请求失败 ($code)")
                    DevTelemetry.logApi(method, path, code, System.currentTimeMillis() - startedAt, errMsg)
                    throw HubHttpException(code, errMsg)
                }
                DevTelemetry.logApi(method, path, code, System.currentTimeMillis() - startedAt, null)
                return@withContext json
            } catch (e: SocketTimeoutException) {
                if (attempt == 0) {
                    runCatching { Thread.sleep(400) }
                    continue
                }
                lastError = RuntimeException("连接超时，请检查网络或稍后重试")
                break
            } catch (_: UnknownHostException) {
                lastError = RuntimeException("无法连接服务器，请检查网络")
                break
            } catch (e: HubHttpException) {
                throw e
            } catch (e: Exception) {
                if (attempt == 0) {
                    runCatching { Thread.sleep(400) }
                    continue
                }
                lastError = RuntimeException(sanitizeNetworkErrorMessage(e, "网络请求失败"))
                break
            } finally {
                runCatching { conn.disconnect() }
            }
        }
        DevTelemetry.logApi(method, path, 0, System.currentTimeMillis() - startedAt, lastError?.message ?: "network_error")
        throw (lastError ?: RuntimeException("网络请求失败"))
    }

    suspend fun health(hubHttp: String): HubHealth {
        val t0 = System.currentTimeMillis()
        val res = request(hubHttp, "GET", "/health")
        val latency = (System.currentTimeMillis() - t0).coerceAtLeast(1L)
        return HubHealth(
            status = res.optString("status", "ok"),
            onlineHosts = res.optInt("online_hosts", 0),
            smsOtpEnabled = res.optBoolean("sms_otp_enabled", false),
            emailOtpEnabled = res.optBoolean("email_otp_enabled", false),
            wechatEnabled = res.optBoolean("wechat_enabled", false),
            allowPureRelay = res.optBoolean("allow_pure_relay", false),
            allowCfRelay = res.optBoolean("allow_cf_relay", false),
            latencyMs = latency,
        )
    }

    suspend fun setRelayPolicy(
        hubHttp: String,
        token: String,
        allowPureRelay: Boolean? = null,
        allowCfRelay: Boolean? = null,
    ): RelayPolicyResult {
        val body = JSONObject()
        if (allowPureRelay != null) body.put("allow_pure_relay", allowPureRelay)
        if (allowCfRelay != null) body.put("allow_cf_relay", allowCfRelay)
        val res = request(hubHttp, "POST", "/api/admin/relay-policy", body, token)
        return RelayPolicyResult(
            allowPureRelay = res.optBoolean("allow_pure_relay", allowPureRelay ?: false),
            allowCfRelay = res.optBoolean("allow_cf_relay", allowCfRelay ?: false),
        )
    }

    suspend fun sendCode(
        hubHttp: String,
        identifier: String,
        channel: String? = null,
        purpose: String = "login",
    ): SendCodeResult {
        val payload = JSONObject()
            .put("account", identifier.trim())
            .put("purpose", purpose)
        if (!channel.isNullOrBlank()) payload.put("channel", channel)
        val res = request(hubHttp, "POST", "/api/auth/send-code", payload)
        return SendCodeResult(
            ok = res.optBoolean("ok", true),
            channel = res.optString("channel", res.optString("delivered", "email")),
            maskedTarget = res.optString("masked_target", identifier.trim()),
            expiresIn = res.optInt("expires_in_sec", res.optInt("expires_in", 300)),
        )
    }

    suspend fun loginCode(
        hubHttp: String,
        identifier: String,
        code: String,
        channel: String? = null,
        totpCode: String? = null,
    ): Pair<String, AccountUser> {
        val payload = JSONObject()
            .put("account", identifier.trim())
            .put("code", code.trim())
        if (!channel.isNullOrBlank()) payload.put("channel", channel)
        if (!totpCode.isNullOrBlank()) payload.put("totp_code", totpCode.trim())
        val res = request(hubHttp, "POST", "/api/auth/login-code", payload)
        return res.getString("token") to parseUser(res.getJSONObject("user"))
    }

    suspend fun resetPassword(
        hubHttp: String,
        identifier: String,
        code: String,
        newPassword: String,
        totpCode: String? = null,
    ): Pair<String, AccountUser> {
        val payload = JSONObject()
            .put("account", identifier.trim())
            .put("code", code.trim())
            .put("new_password", newPassword)
        if (!totpCode.isNullOrBlank()) payload.put("totp_code", totpCode.trim())
        val res = request(
            hubHttp,
            "POST",
            "/api/auth/reset-password",
            payload,
        )
        return res.getString("token") to parseUser(res.getJSONObject("user"))
    }

    suspend fun login(
        hubHttp: String,
        username: String,
        password: String,
        totpCode: String? = null,
    ): Pair<String, AccountUser> {
        val payload = JSONObject().put("username", username.trim()).put("password", password)
        if (!totpCode.isNullOrBlank()) payload.put("totp_code", totpCode.trim())
        val res = request(
            hubHttp,
            "POST",
            "/api/auth/login",
            payload,
        )
        return res.getString("token") to parseUser(res.getJSONObject("user"))
    }

    suspend fun register(
        hubHttp: String,
        username: String,
        password: String,
        displayName: String?,
    ): Pair<String, AccountUser> {
        val payload = JSONObject().put("username", username.trim()).put("password", password)
        if (!displayName.isNullOrBlank()) payload.put("display_name", displayName.trim())
        val res = request(hubHttp, "POST", "/api/auth/register", payload)
        return res.getString("token") to parseUser(res.getJSONObject("user"))
    }

    suspend fun me(hubHttp: String, token: String): AccountUser {
        val res = request(hubHttp, "GET", "/api/auth/me", null, token)
        return parseUser(res.getJSONObject("user"))
    }

    suspend fun updateProfile(
        hubHttp: String,
        token: String,
        displayName: String,
        bio: String? = null,
        avatar: String? = null,
    ): AccountUser {
        val body = JSONObject().put("display_name", displayName.trim())
        if (bio != null) body.put("bio", bio.trim())
        if (avatar != null) body.put("avatar", avatar.trim())
        val res = request(
            hubHttp,
            "POST",
            "/api/account/profile",
            body,
            token,
        )
        return parseUser(res.getJSONObject("user"))
    }

    suspend fun totpSetup(hubHttp: String, token: String): TotpSetupResult {
        val res = request(hubHttp, "POST", "/api/account/2fa/setup", JSONObject(), token)
        return TotpSetupResult(
            secret = res.optString("secret", ""),
            otpauthUri = res.optString("otpauth_uri", ""),
        )
    }

    suspend fun totpConfirm(hubHttp: String, token: String, code: String): TotpRecoveryResult {
        val res = request(
            hubHttp,
            "POST",
            "/api/account/2fa/confirm",
            JSONObject().put("code", code.trim()),
            token,
        )
        val codes = parseStringList(res.optJSONArray("recovery_codes"))
        return TotpRecoveryResult(
            recoveryCodes = codes,
            recoveryCodesRemaining = res.optInt("recovery_codes_remaining", codes.size),
        )
    }

    suspend fun totpDisable(hubHttp: String, token: String, code: String) {
        request(
            hubHttp,
            "POST",
            "/api/account/2fa/disable",
            JSONObject().put("code", code.trim()),
            token,
        )
    }

    suspend fun totpRegenerateRecoveryCodes(hubHttp: String, token: String, code: String): TotpRecoveryResult {
        val res = request(
            hubHttp,
            "POST",
            "/api/account/2fa/recovery-codes",
            JSONObject().put("code", code.trim()),
            token,
        )
        val codes = parseStringList(res.optJSONArray("recovery_codes"))
        return TotpRecoveryResult(
            recoveryCodes = codes,
            recoveryCodesRemaining = res.optInt("recovery_codes_remaining", codes.size),
        )
    }

    private fun parseStringList(arr: org.json.JSONArray?): List<String> {
        if (arr == null) return emptyList()
        val out = mutableListOf<String>()
        for (i in 0 until arr.length()) {
            val s = arr.optString(i, "").trim()
            if (s.isNotEmpty()) out.add(s)
        }
        return out
    }

    suspend fun changePassword(
        hubHttp: String,
        token: String,
        currentPassword: String,
        newPassword: String,
    ): Pair<String, AccountUser> {
        val res = request(
            hubHttp,
            "POST",
            "/api/account/password",
            JSONObject()
                .put("current_password", currentPassword)
                .put("new_password", newPassword),
            token,
        )
        return res.getString("token") to parseUser(res.getJSONObject("user"))
    }

    suspend fun sendBindCode(
        hubHttp: String,
        token: String,
        target: String,
        channel: String,
    ): SendCodeResult {
        val res = request(
            hubHttp,
            "POST",
            "/api/account/send-bind-code",
            JSONObject().put("target", target.trim()).put("channel", channel),
            token,
        )
        return SendCodeResult(
            ok = res.optBoolean("ok", true),
            channel = res.optString("channel", channel),
            maskedTarget = res.optString("masked_target", target.trim()),
            expiresIn = res.optInt("expires_in_sec", 300),
        )
    }

    suspend fun verifyBind(
        hubHttp: String,
        token: String,
        target: String,
        code: String,
        channel: String,
    ): AccountUser {
        val res = request(
            hubHttp,
            "POST",
            "/api/account/verify-bind",
            JSONObject()
                .put("target", target.trim())
                .put("code", code.trim())
                .put("channel", channel),
            token,
        )
        return parseUser(res.getJSONObject("user"))
    }

    suspend fun logoutAll(hubHttp: String, token: String) {
        request(hubHttp, "POST", "/api/auth/logout-all", null, token)
    }

    suspend fun qrScan(hubHttp: String, token: String, qrRaw: String): QrScanInfo {
        val cleanId = extractQrId(qrRaw)
        val res = request(
            hubHttp,
            "POST",
            "/api/auth/qr/scan",
            JSONObject().put("qr_id", cleanId),
            token,
        )
        return QrScanInfo(
            qrId = res.optString("qr_id", cleanId),
            deviceName = res.optString("device_name", "Windows 设备"),
            osName = res.optString("os_name", "windows"),
        )
    }

    suspend fun qrConfirm(hubHttp: String, token: String, qrId: String) {
        val cleanId = extractQrId(qrId)
        request(hubHttp, "POST", "/api/auth/qr/confirm", JSONObject().put("qr_id", cleanId), token)
    }

    suspend fun qrCancel(hubHttp: String, token: String, qrId: String) {
        val cleanId = extractQrId(qrId)
        request(hubHttp, "POST", "/api/auth/qr/cancel", JSONObject().put("qr_id", cleanId), token)
    }

    suspend fun bindDevice(
        hubHttp: String,
        token: String,
        deviceId: String,
        hostname: String,
        publicKeyHex: String? = null,
        bindTimestamp: Long? = null,
        bindSignatureHex: String? = null,
        hardware: JSONObject? = null,
    ) {
        val body = JSONObject()
            .put("device_id", deviceId)
            .put("hostname", hostname)
            .put("os_name", "android")
            .put("allow_control", false)
        if (!publicKeyHex.isNullOrBlank() && bindTimestamp != null && !bindSignatureHex.isNullOrBlank()) {
            body.put("public_key_hex", publicKeyHex)
            body.put("bind_timestamp", bindTimestamp)
            body.put("bind_signature_hex", bindSignatureHex)
        }
        if (hardware != null) {
            body.put("hardware", hardware)
        }
        request(hubHttp, "POST", "/api/devices/bind", body, token)
    }

    enum class HeartbeatOutcome { OK, DEVICE_MISSING, UNSUPPORTED_ROUTE }

    suspend fun heartbeatDevice(
        hubHttp: String,
        token: String,
        deviceId: String,
        online: Boolean,
        hardware: JSONObject? = null,
    ): HeartbeatOutcome {
        val body = JSONObject()
            .put("device_id", deviceId)
            .put("online", online)
        if (hardware != null) {
            body.put("hardware", hardware)
        }
        return try {
            request(hubHttp, "POST", "/api/devices/heartbeat", body, token)
            HeartbeatOutcome.OK
        } catch (e: HubHttpException) {
            if (e.statusCode == 404) {
                if (e.message?.contains("设备") == true) {
                    HeartbeatOutcome.DEVICE_MISSING
                } else {
                    HeartbeatOutcome.UNSUPPORTED_ROUTE
                }
            } else {
                throw e
            }
        }
    }

    private fun encodePathSegment(raw: String): String =
        java.net.URLEncoder.encode(raw, "UTF-8").replace("+", "%20")

    suspend fun updateDevice(
        hubHttp: String,
        token: String,
        deviceId: String,
        alias: String? = null,
        isFavorite: Boolean? = null,
    ) {
        val body = JSONObject()
        if (alias != null) body.put("alias", alias)
        if (isFavorite != null) body.put("is_favorite", isFavorite)
        val encoded = encodePathSegment(deviceId)
        request(hubHttp, "POST", "/api/devices/$encoded", body, token)
    }

    suspend fun unbindDevice(hubHttp: String, token: String, deviceId: String) {
        val encoded = encodePathSegment(deviceId)
        try {
            request(hubHttp, "DELETE", "/api/devices/$encoded", null, token)
        } catch (_: Throwable) {
            // Fallback to POST /api/devices/:id/unbind when an intermediary/proxy rejects HTTP DELETE
            request(hubHttp, "POST", "/api/devices/$encoded/unbind", JSONObject(), token)
        }
    }

    private data class CachedDeviceList(val etag: String, val devices: List<AccountDevice>)
    private data class CachedDeviceAssets(
        val assetsHash: String,
        val wallpaperB64: String,
        val installedApps: List<InstalledDesktopApp>,
    )

    private val deviceListEtagCache = java.util.concurrent.ConcurrentHashMap<String, CachedDeviceList>()
    private val deviceAssetsCache = java.util.concurrent.ConcurrentHashMap<String, CachedDeviceAssets>()

    private fun parseInstalledApps(appsArr: org.json.JSONArray?): List<InstalledDesktopApp> {
        val appsList = mutableListOf<InstalledDesktopApp>()
        if (appsArr != null) {
            for (j in 0 until appsArr.length()) {
                val ao = appsArr.optJSONObject(j) ?: continue
                val an = ao.optString("name", "").trim()
                val at = ao.optString("target", "").trim()
                if (an.isNotEmpty() && at.isNotEmpty()) {
                    appsList.add(InstalledDesktopApp(name = an, target = at, icon = ao.optString("icon", "")))
                }
            }
        }
        return appsList
    }

    private suspend fun fetchDeviceAssets(hubHttp: String, token: String, deviceId: String): CachedDeviceAssets? {
        return runCatching {
            val encoded = encodePathSegment(deviceId)
            val res = request(hubHttp, "GET", "/api/devices/$encoded/assets", null, token)
            val entry = CachedDeviceAssets(
                assetsHash = res.optString("assets_hash", "").trim(),
                wallpaperB64 = res.optString("wallpaper_b64", ""),
                installedApps = parseInstalledApps(res.optJSONArray("installed_apps")),
            )
            if (entry.assetsHash.isNotEmpty()) {
                deviceAssetsCache[deviceId] = entry
            }
            entry
        }.getOrNull()
    }

    suspend fun listMyDevices(hubHttp: String, token: String): List<AccountDevice> {
        val base = normalizeHttp(hubHttp)
        val path = "/api/devices/mine?lite=1"
        val cacheKey = "$base|$token"
        val cached = deviceListEtagCache[cacheKey]
        val (status, nextEtag, res) = withContext(Dispatchers.IO) {
            val conn = (URL("$base$path").openConnection() as HttpURLConnection).apply {
                requestMethod = "GET"
                connectTimeout = 12_000
                readTimeout = 18_000
                setRequestProperty("Accept", "application/json")
                if (token.isNotBlank()) {
                    setRequestProperty("Authorization", "Bearer $token")
                }
                if (cached != null && cached.etag.isNotBlank()) {
                    setRequestProperty("If-None-Match", cached.etag)
                }
            }
            try {
                val code = conn.responseCode
                val etag = conn.getHeaderField("ETag") ?: ""
                if (code == 304) {
                    Triple(304, etag, JSONObject())
                } else {
                    val stream = if (code in 200..299) conn.inputStream else conn.errorStream
                    val text = stream?.let { s -> BufferedReader(InputStreamReader(s, Charsets.UTF_8)).use { it.readText() } } ?: "{}"
                    val json = runCatching { JSONObject(text) }.getOrDefault(JSONObject())
                    if (code !in 200..299) {
                        throw HubHttpException(code, json.optString("error", "请求失败 ($code)"))
                    }
                    Triple(code, etag, json)
                }
            } finally {
                runCatching { conn.disconnect() }
            }
        }
        if (status == 304 && cached != null) {
            return cached.devices
        }
        val arr = res.optJSONArray("devices") ?: return emptyList()
        val out = mutableListOf<AccountDevice>()
        for (i in 0 until arr.length()) {
            val d = arr.getJSONObject(i)
            val devId = d.getString("device_id")
            val hwObj = d.optJSONObject("hardware")
            val hw = if (hwObj != null) {
                DeviceHardware(
                    cpu = hwObj.optString("cpu", ""),
                    gpu = hwObj.optString("gpu", ""),
                    ramGb = hwObj.optInt("ram_gb", 0),
                    osVersion = hwObj.optString("os_version", ""),
                    screen = hwObj.optString("screen", ""),
                    lanIp = hwObj.optString("lan_ip", ""),
                )
            } else {
                null
            }
            val assetsHash = d.optString("assets_hash", "").trim()
            var wp = d.optString("wallpaper_b64", "")
            var appsList = parseInstalledApps(d.optJSONArray("installed_apps"))
            if (assetsHash.isNotEmpty()) {
                val hit = deviceAssetsCache[devId]?.takeIf { it.assetsHash == assetsHash }
                    ?: fetchDeviceAssets(hubHttp, token, devId)
                if (hit != null) {
                    if (hit.wallpaperB64.isNotEmpty()) wp = hit.wallpaperB64
                    if (hit.installedApps.isNotEmpty()) appsList = hit.installedApps
                }
            }
            out.add(
                AccountDevice(
                    deviceId = devId,
                    shortId = d.optString("short_id", ""),
                    hostname = d.optString("hostname", "我的设备"),
                    osName = d.optString("os_name", "windows"),
                    alias = d.optString("alias", ""),
                    allowControl = d.optBoolean("allow_control", false),
                    isFavorite = d.optBoolean("is_favorite", false),
                    online = d.optBoolean("online", false),
                    hostOnline = d.optBoolean("host_online", false),
                    inControl = d.optBoolean("in_control", false),
                    controlledById = d.optString("controlled_by_id", ""),
                    controlledByName = d.optString("controlled_by_name", ""),
                    controlSinceMs = d.optLong("control_since_ms", 0L),
                    wallpaperB64 = wp,
                    hardware = hw,
                    installedApps = appsList,
                )
            )
        }
        val sorted = out.sortedWith(compareByDescending<AccountDevice> { it.online }.thenByDescending { it.isFavorite })
        if (nextEtag.isNotBlank()) {
            deviceListEtagCache[cacheKey] = CachedDeviceList(nextEtag, sorted)
        }
        return sorted
    }

    suspend fun controlSession(
        hubHttp: String,
        token: String,
        targetDeviceId: String,
        action: String,
        controllerDeviceId: String,
        controllerName: String,
    ): ControlSessionResult? = withContext(Dispatchers.IO) {
        runCatching {
            val base = normalizeHttp(hubHttp)
            val encoded = java.net.URLEncoder.encode(targetDeviceId, "UTF-8").replace("+", "%20")
            val conn = (URL("$base/api/devices/$encoded/control-session").openConnection() as HttpURLConnection).apply {
                requestMethod = "POST"
                connectTimeout = 6000
                readTimeout = 8000
                doOutput = true
                setRequestProperty("Content-Type", "application/json; charset=utf-8")
                if (token.isNotBlank()) setRequestProperty("Authorization", "Bearer $token")
            }
            val payload = JSONObject().apply {
                put("action", action)
                put("controller_device_id", controllerDeviceId)
                put("controller_name", controllerName)
            }
            OutputStreamWriter(conn.outputStream, Charsets.UTF_8).use { it.write(payload.toString()) }
            val code = conn.responseCode
            val stream = if (code in 200..299) conn.inputStream else conn.errorStream
            val text = stream?.let { BufferedReader(InputStreamReader(it, Charsets.UTF_8)).readText() }.orEmpty()
            val obj = runCatching { JSONObject(text) }.getOrElse { JSONObject() }
            if (code == 409) {
                return@runCatching ControlSessionResult(
                    ok = false,
                    busy = true,
                    controlledById = obj.optString("controlled_by_id", ""),
                    controlledByName = obj.optString("controlled_by_name", ""),
                    error = obj.optString("error", "设备正在被其他设备控制"),
                )
            }
            val nudgesArr = obj.optJSONArray("nudges")
            val nudges = mutableListOf<ControlNudgeItem>()
            if (nudgesArr != null) {
                for (i in 0 until nudgesArr.length()) {
                    val item = nudgesArr.optJSONObject(i) ?: continue
                    nudges.add(
                        ControlNudgeItem(
                            id = item.optString("id", ""),
                            fromDeviceId = item.optString("from_device_id", ""),
                            fromName = item.optString("from_name", "另一台设备"),
                            createdAtMs = item.optLong("created_at_ms", 0L),
                        )
                    )
                }
            }
            ControlSessionResult(
                ok = obj.optBoolean("ok", code in 200..299),
                busy = obj.optBoolean("busy", false),
                controlledById = obj.optString("controlled_by_id", ""),
                controlledByName = obj.optString("controlled_by_name", ""),
                error = obj.optString("error", ""),
                nudges = nudges,
            )
        }.getOrNull()
    }

    suspend fun nudgeDevice(
        hubHttp: String,
        token: String,
        targetDeviceId: String,
        fromDeviceId: String,
        fromName: String,
    ): NudgeDeviceResult {
        val encoded = java.net.URLEncoder.encode(targetDeviceId, "UTF-8").replace("+", "%20")
        val body = JSONObject().apply {
            put("from_device_id", fromDeviceId)
            put("from_name", fromName)
        }
        val obj = request(hubHttp, "POST", "/api/devices/$encoded/nudge", body, token)
        return NudgeDeviceResult(
            ok = obj.optBoolean("ok", false),
            free = obj.optBoolean("free", false),
            controlledByName = obj.optString("controlled_by_name", ""),
            message = obj.optString("message", obj.optString("error", "")),
        )
    }

    suspend fun powerDevice(
        hubHttp: String,
        token: String,
        targetDeviceId: String,
        action: String,
        fromDeviceId: String = "",
    ): String {
        val encoded = java.net.URLEncoder.encode(targetDeviceId, "UTF-8").replace("+", "%20")
        val body = JSONObject().apply {
            put("action", action)
            if (fromDeviceId.isNotBlank()) put("from_device_id", fromDeviceId)
        }
        val obj = request(hubHttp, "POST", "/api/devices/$encoded/power", body, token)
        return obj.optString("message", if (action == "reboot") "已下发重启指令" else "已下发关机指令")
    }

    private fun parseUser(u: JSONObject) = AccountUser(
        id = u.getString("id"),
        username = u.getString("username"),
        displayName = u.optString("display_name", u.getString("username")),
        email = u.optString("email", ""),
        emailVerified = u.optBoolean("email_verified", false),
        phone = u.optString("phone", ""),
        phoneVerified = u.optBoolean("phone_verified", false),
        isAdmin = u.optBoolean("is_admin", false),
        bio = u.optString("bio", ""),
        avatar = u.optString("avatar", ""),
        totpEnabled = u.optBoolean("totp_enabled", false),
        hasPassword = u.optBoolean("has_password", true),
        recoveryCodesRemaining = u.optInt("recovery_codes_remaining", 0),
    )
}
