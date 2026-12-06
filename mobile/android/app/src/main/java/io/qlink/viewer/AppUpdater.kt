package io.qlink.viewer

import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.provider.Settings
import androidx.core.content.FileProvider
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.withContext
import org.json.JSONObject
import java.io.BufferedInputStream
import java.io.BufferedReader
import java.io.File
import java.io.FileOutputStream
import java.io.InputStreamReader
import java.net.HttpURLConnection
import java.net.URL
import java.security.MessageDigest
import kotlin.math.max

data class UpdatePlatformAsset(
    val url: String = "",
    val sha256: String = "",
    val size: Long = 0L,
)

data class UpdateManifest(
    val version: String,
    val notes: String = "性能优化与体验升级",
    val mandatory: Boolean = false,
    val android: UpdatePlatformAsset? = null,
)

sealed class UpdateDownloadState {
    data object Idle : UpdateDownloadState()
    data class Downloading(
        val downloadedBytes: Long,
        val totalBytes: Long,
    ) : UpdateDownloadState() {
        val progress: Float?
            get() = if (totalBytes > 0L) (downloadedBytes.toFloat() / totalBytes.toFloat()).coerceIn(0f, 1f) else null
    }
    data object Verifying : UpdateDownloadState()
    data class ReadyToInstall(val apkFile: File) : UpdateDownloadState()
    data class NeedsInstallPermission(val apkFile: File) : UpdateDownloadState()
    data class Error(val message: String) : UpdateDownloadState()
}

sealed class ApkInstallLaunchResult {
    data object Launched : ApkInstallLaunchResult()
    data object NeedsUnknownSourcesPermission : ApkInstallLaunchResult()
    data class Failed(val message: String) : ApkInstallLaunchResult()
}

object AppUpdater {
    private const val UPDATES_SUBDIR = "updates"
    private const val MAX_REDIRECTS = 5

    /**
     * Semantic version comparison aligned with Qlink desktop updater.
     * Returns > 0 when [a] > [b], < 0 when [a] < [b], 0 when equal.
     */
    fun compareVersionStrings(a: String, b: String): Int {
        val pa = parseVersionParts(a)
        val pb = parseVersionParts(b)
        val len = max(pa.size, pb.size)
        for (i in 0 until len) {
            val va = pa.getOrElse(i) { 0 }
            val vb = pb.getOrElse(i) { 0 }
            if (va != vb) return va.compareTo(vb)
        }
        return 0
    }

    internal fun parseVersionParts(raw: String): List<Int> {
        val cleaned = raw.trim().removePrefix("v").removePrefix("V")
            .substringBefore('-')
            .substringBefore('+')
        if (cleaned.isEmpty()) return listOf(0)
        return cleaned.split('.').map { seg ->
            seg.takeWhile { it.isDigit() }.toIntOrNull() ?: 0
        }
    }

    fun isNewerVersion(latest: String, current: String): Boolean {
        val l = latest.trim()
        if (l.isEmpty()) return false
        return compareVersionStrings(l, current.trim()) > 0
    }

    fun currentAppVersion(context: Context): String {
        return runCatching {
            @Suppress("DEPRECATION")
            context.packageManager.getPackageInfo(context.packageName, 0).versionName
        }.getOrNull()?.takeIf { it.isNotBlank() } ?: "2.0.0"
    }

    fun parseManifestJson(text: String, baseHttp: String): UpdateManifest? {
        val obj = runCatching { JSONObject(text) }.getOrNull() ?: return null
        val version = obj.optString("version", "").trim()
        if (version.isEmpty()) return null
        val notes = obj.optString("notes", "").trim().ifEmpty { "性能优化与体验升级" }
        val mandatory = obj.optBoolean("mandatory", false)
        val androidObj = obj.optJSONObject("android")
        val rawUrl = androidObj?.optString("url", "")?.trim().orEmpty()
        val resolvedUrl = resolveAssetUrl(rawUrl, baseHttp, version)
        val sha256 = androidObj?.optString("sha256", "")?.trim().orEmpty()
        val size = androidObj?.optLong("size", 0L)?.coerceAtLeast(0L) ?: 0L
        return UpdateManifest(
            version = version,
            notes = notes,
            mandatory = mandatory,
            android = UpdatePlatformAsset(url = resolvedUrl, sha256 = sha256, size = size),
        )
    }

    internal fun resolveAssetUrl(rawUrl: String, baseHttp: String, version: String): String {
        val base = HubAccountClient.normalizeHttp(baseHttp)
        val trimmed = rawUrl.trim()
        return when {
            trimmed.startsWith("http://") || trimmed.startsWith("https://") -> trimmed
            trimmed.startsWith("/") -> "$base$trimmed"
            trimmed.isNotEmpty() -> "$base/$trimmed"
            else -> "$base/downloads/Qlink-Android-$version.apk"
        }
    }

    suspend fun fetchLatestUpdate(hubHttp: String): UpdateManifest = withContext(Dispatchers.IO) {
        val base = HubAccountClient.normalizeHttp(hubHttp)
        val endpoint = if (BuildConfig.IS_DEV_CHANNEL) "/api/update/dev" else "/api/update/latest"
        // Primary: /api/update/dev (dev channel) or /api/update/latest (prod channel)
        runCatching {
            val text = httpGetText("$base$endpoint")
            parseManifestJson(text, base)?.let { return@withContext it }
        }
        if (BuildConfig.IS_DEV_CHANNEL) {
            return@withContext UpdateManifest(version = "", notes = "当前无 Dev 通道新版本", mandatory = false, android = null)
        }
        // Fallback (prod only): /health -> latest_client_version
        val healthText = httpGetText("$base/health")
        val hObj = JSONObject(healthText)
        val ver = hObj.optString("latest_client_version", "").trim()
        if (ver.isEmpty()) {
            throw IllegalStateException("服务器未返回有效版本信息")
        }
        UpdateManifest(
            version = ver,
            notes = "性能优化与稳定性提升",
            mandatory = false,
            android = UpdatePlatformAsset(
                url = "$base/downloads/Qlink-Android-$ver.apk",
                sha256 = "",
                size = 0L,
            ),
        )
    }

    private fun httpGetText(urlStr: String): String {
        val conn = openFollowedConnection(urlStr, connectTimeoutMs = 10_000, readTimeoutMs = 12_000)
        try {
            val code = conn.responseCode
            val stream = if (code in 200..299) conn.inputStream else conn.errorStream
            val body = stream?.let { BufferedReader(InputStreamReader(it, Charsets.UTF_8)).readText() }.orEmpty()
            if (code !in 200..299) {
                throw HubHttpException(code, "请求更新清单失败 (HTTP $code)")
            }
            return body
        } finally {
            conn.disconnect()
        }
    }

    private fun openFollowedConnection(
        initialUrl: String,
        connectTimeoutMs: Int,
        readTimeoutMs: Int,
    ): HttpURLConnection {
        var currentUrl = initialUrl
        for (hop in 0..MAX_REDIRECTS) {
            val conn = (URL(currentUrl).openConnection() as HttpURLConnection).apply {
                requestMethod = "GET"
                instanceFollowRedirects = false
                connectTimeout = connectTimeoutMs
                readTimeout = readTimeoutMs
                setRequestProperty("Accept", "*/*")
                setRequestProperty("User-Agent", "Qlink-Android-Updater")
            }
            val code = conn.responseCode
            if (code in setOf(301, 302, 303, 307, 308)) {
                val loc = conn.getHeaderField("Location")?.trim().orEmpty()
                conn.disconnect()
                if (loc.isEmpty()) throw IllegalStateException("下载重定向地址为空")
                currentUrl = URL(URL(currentUrl), loc).toString()
                continue
            }
            return conn
        }
        throw IllegalStateException("下载重定向次数过多")
    }

    suspend fun downloadAndVerifyApk(
        context: Context,
        asset: UpdatePlatformAsset,
        version: String,
        onState: (UpdateDownloadState) -> Unit,
    ): File = withContext(Dispatchers.IO) {
        val safeVer = version.replace(Regex("[^0-9A-Za-z._-]"), "_")
        val updatesDir = File(context.cacheDir, UPDATES_SUBDIR).apply { mkdirs() }
        // Clean stale APK files from previous update attempts
        updatesDir.listFiles()?.forEach { f ->
            if (f.isFile && !f.name.startsWith("Qlink-Android-$safeVer")) {
                runCatching { f.delete() }
            }
        }
        val finalFile = File(updatesDir, "Qlink-Android-$safeVer.apk")
        val partFile = File(updatesDir, "Qlink-Android-$safeVer.apk.part")

        // Reuse already-downloaded APK when SHA-256 matches
        if (finalFile.isFile && finalFile.length() > 0L && asset.sha256.isNotBlank()) {
            onState(UpdateDownloadState.Verifying)
            val existingHash = computeSha256Hex(finalFile)
            if (existingHash.equals(asset.sha256.trim(), ignoreCase = true)) {
                return@withContext finalFile
            }
            runCatching { finalFile.delete() }
        }

        if (partFile.exists()) runCatching { partFile.delete() }
        val conn = openFollowedConnection(asset.url, connectTimeoutMs = 15_000, readTimeoutMs = 30_000)
        try {
            val code = conn.responseCode
            if (code !in 200..299) {
                throw IllegalStateException("下载安装包失败 (HTTP $code)")
            }
            val contentLen = conn.contentLengthLong.takeIf { it > 0L } ?: asset.size.coerceAtLeast(0L)
            val digest = MessageDigest.getInstance("SHA-256")
            var downloaded = 0L
            var lastNotifyNs = 0L
            onState(UpdateDownloadState.Downloading(0L, contentLen))

            BufferedInputStream(conn.inputStream, 32 * 1024).use { input ->
                FileOutputStream(partFile).use { output ->
                    val buf = ByteArray(32 * 1024)
                    while (true) {
                        currentCoroutineContext().ensureActive()
                        val read = input.read(buf)
                        if (read < 0) break
                        output.write(buf, 0, read)
                        digest.update(buf, 0, read)
                        downloaded += read
                        val nowNs = System.nanoTime()
                        if (nowNs - lastNotifyNs >= 80_000_000L || (contentLen > 0L && downloaded >= contentLen)) {
                            lastNotifyNs = nowNs
                            onState(UpdateDownloadState.Downloading(downloaded, contentLen))
                        }
                    }
                    output.flush()
                }
            }
            if (downloaded <= 0L) {
                runCatching { partFile.delete() }
                throw IllegalStateException("下载的安装包为空")
            }

            onState(UpdateDownloadState.Verifying)
            val actualHash = digest.digest().joinToString("") { "%02x".format(it) }
            val expectedHash = asset.sha256.trim()
            if (expectedHash.isNotEmpty() && !actualHash.equals(expectedHash, ignoreCase = true)) {
                runCatching { partFile.delete() }
                throw IllegalStateException("安装包 SHA-256 校验失败，请重试下载")
            }

            if (finalFile.exists()) runCatching { finalFile.delete() }
            if (!partFile.renameTo(finalFile)) {
                partFile.copyTo(finalFile, overwrite = true)
                runCatching { partFile.delete() }
            }
            finalFile
        } catch (t: Throwable) {
            runCatching { partFile.delete() }
            throw t
        } finally {
            conn.disconnect()
        }
    }

    private fun computeSha256Hex(file: File): String {
        val digest = MessageDigest.getInstance("SHA-256")
        file.inputStream().buffered(32 * 1024).use { input ->
            val buf = ByteArray(32 * 1024)
            while (true) {
                val n = input.read(buf)
                if (n < 0) break
                digest.update(buf, 0, n)
            }
        }
        return digest.digest().joinToString("") { "%02x".format(it) }
    }

    fun canInstallPackages(context: Context): Boolean {
        return if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            context.packageManager.canRequestPackageInstalls()
        } else {
            true
        }
    }

    fun createUnknownSourcesSettingsIntent(context: Context): Intent {
        return if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            Intent(
                Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES,
                Uri.parse("package:${context.packageName}"),
            ).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        } else {
            Intent(Settings.ACTION_SECURITY_SETTINGS).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        }
    }

    fun launchApkInstaller(context: Context, apkFile: File): ApkInstallLaunchResult {
        if (!apkFile.isFile || apkFile.length() <= 0L) {
            return ApkInstallLaunchResult.Failed("安装包文件不存在，请重新下载")
        }
        if (!canInstallPackages(context)) {
            return ApkInstallLaunchResult.NeedsUnknownSourcesPermission
        }
        return runCatching {
            val uri = FileProvider.getUriForFile(
                context,
                "${context.packageName}.fileprovider",
                apkFile,
            )
            val intent = Intent(Intent.ACTION_VIEW).apply {
                setDataAndType(uri, "application/vnd.android.package-archive")
                addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
            }
            context.startActivity(intent)
            ApkInstallLaunchResult.Launched
        }.getOrElse { err ->
            ApkInstallLaunchResult.Failed(err.message ?: "无法拉起系统安装程序")
        }
    }

    fun formatByteSize(bytes: Long): String {
        if (bytes <= 0L) return "0 B"
        val kb = 1024.0
        val mb = kb * 1024.0
        return when {
            bytes >= mb -> String.format("%.1f MB", bytes / mb)
            bytes >= kb -> String.format("%.0f KB", bytes / kb)
            else -> "$bytes B"
        }
    }
}
