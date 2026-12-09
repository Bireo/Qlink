package io.qlink.viewer

import android.content.ClipData
import android.content.Context
import android.content.Intent
import android.content.pm.PackageInfo
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.provider.Settings
import androidx.core.content.FileProvider
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.delay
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
    private const val MAX_DOWNLOAD_RETRIES = 3

    /**
     * Semantic version comparison aligned with Qlink desktop & iOS updaters.
     * Supports pre-release numeric suffixes (e.g. `2.1.2-dev2 > 2.1.2-dev`, `2.1.2 > 2.1.2-dev`).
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
        val ra = parsePreReleaseRank(a)
        val rb = parsePreReleaseRank(b)
        if (ra.first != rb.first) return if (ra.first) 1 else -1
        return ra.second.compareTo(rb.second)
    }

    private fun parsePreReleaseRank(raw: String): Pair<Boolean, Int> {
        val trimmed = raw.trim()
        val dash = trimmed.indexOf('-')
        if (dash < 0) return Pair(true, Int.MAX_VALUE)
        val tail = trimmed.substring(dash + 1)
        val digits = tail.filter { it.isDigit() }
        return Pair(false, digits.toIntOrNull() ?: 1)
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
            else -> "https://github.com/Bireo/Qlink/releases/download/v$version/Qlink-Android-$version.apk"
        }
    }

    suspend fun fetchLatestUpdate(hubHttp: String): UpdateManifest = withContext(Dispatchers.IO) {
        val base = HubAccountClient.normalizeHttp(hubHttp)
        val endpoint = if (BuildConfig.IS_DEV_CHANNEL) "/api/update/dev" else "/api/update/latest"
        // Production OTA pulls from GitHub Releases -> Cloudflare edge -> Hub lightweight JSON
        // so installer & update distribution consumes zero Aliyun ECS bandwidth.
        val candidates = if (BuildConfig.IS_DEV_CHANNEL) {
            listOf("$base$endpoint")
        } else {
            listOf(
                "https://github.com/Bireo/Qlink/releases/latest/download/update-manifest.json",
                "https://typeflow.l.cd/api/qlink/update/latest",
                "$base$endpoint",
            )
        }
        for (candidate in candidates) {
            runCatching {
                val text = httpGetText(candidate)
                parseManifestJson(text, base)?.let { return@withContext it }
            }
        }
        if (BuildConfig.IS_DEV_CHANNEL) {
            return@withContext UpdateManifest(version = "", notes = "当前无 Dev 通道新版本", mandatory = false, android = null)
        }
        // Fallback (prod only): /health -> latest_client_version (download from GitHub Releases)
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
                url = "https://github.com/Bireo/Qlink/releases/download/v$ver/Qlink-Android-$ver.apk",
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
        rangeStartBytes: Long = 0L,
    ): HttpURLConnection {
        var currentUrl = initialUrl
        for (hop in 0..MAX_REDIRECTS) {
            val conn = (URL(currentUrl).openConnection() as HttpURLConnection).apply {
                requestMethod = "GET"
                instanceFollowRedirects = false
                connectTimeout = connectTimeoutMs
                readTimeout = readTimeoutMs
                setRequestProperty("Accept", "*/*")
                setRequestProperty("Accept-Encoding", "identity")
                setRequestProperty("User-Agent", "Qlink-Android-Updater")
                if (rangeStartBytes > 0L) {
                    setRequestProperty("Range", "bytes=$rangeStartBytes-")
                }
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

        // Resumable download with up to MAX_DOWNLOAD_RETRIES attempts so cellular blips never fail outright
        var lastError: Throwable? = null
        for (attempt in 1..MAX_DOWNLOAD_RETRIES) {
            currentCoroutineContext().ensureActive()
            val existingBytes = if (partFile.isFile && partFile.length() > 0L) partFile.length() else 0L
            val resumeOffset = if (asset.size > 0L && existingBytes >= asset.size) 0L else existingBytes
            if (resumeOffset == 0L && partFile.exists()) {
                runCatching { partFile.delete() }
            }
            var conn: HttpURLConnection? = null
            try {
                conn = openFollowedConnection(
                    asset.url,
                    connectTimeoutMs = 20_000,
                    readTimeoutMs = 45_000,
                    rangeStartBytes = resumeOffset,
                )
                val code = conn.responseCode
                if (code == 416) {
                    // Range not satisfiable -> clean partial file and retry from 0
                    runCatching { partFile.delete() }
                    continue
                }
                if (code !in 200..299) {
                    throw IllegalStateException("下载安装包失败 (HTTP $code)")
                }
                val isResumed = (code == 206 && resumeOffset > 0L)
                val baseOffset = if (isResumed) resumeOffset else 0L
                val respLen = conn.contentLengthLong.takeIf { it > 0L } ?: 0L
                val totalLen = when {
                    isResumed && respLen > 0L -> baseOffset + respLen
                    !isResumed && respLen > 0L -> respLen
                    else -> asset.size.coerceAtLeast(0L)
                }
                var downloaded = baseOffset
                var lastNotifyNs = 0L
                onState(UpdateDownloadState.Downloading(downloaded, totalLen))

                BufferedInputStream(conn.inputStream, 64 * 1024).use { input ->
                    FileOutputStream(partFile, isResumed).use { output ->
                        val buf = ByteArray(64 * 1024)
                        while (true) {
                            currentCoroutineContext().ensureActive()
                            val read = input.read(buf)
                            if (read < 0) break
                            output.write(buf, 0, read)
                            downloaded += read
                            val nowNs = System.nanoTime()
                            if (nowNs - lastNotifyNs >= 80_000_000L || (totalLen > 0L && downloaded >= totalLen)) {
                                lastNotifyNs = nowNs
                                onState(UpdateDownloadState.Downloading(downloaded, totalLen))
                            }
                        }
                        output.flush()
                    }
                }
                if (downloaded <= 0L) {
                    runCatching { partFile.delete() }
                    throw IllegalStateException("下载的安装包为空")
                }
                if (asset.size > 0L && downloaded < asset.size) {
                    throw IllegalStateException("下载中断（仅完成 ${formatByteSize(downloaded)} / ${formatByteSize(asset.size)}）")
                }

                onState(UpdateDownloadState.Verifying)
                val actualHash = computeSha256Hex(partFile)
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
                return@withContext finalFile
            } catch (t: Throwable) {
                if (t is kotlinx.coroutines.CancellationException) throw t
                lastError = t
                if (attempt < MAX_DOWNLOAD_RETRIES) {
                    delay(1_200L * attempt)
                }
            } finally {
                conn?.disconnect()
            }
        }
        throw (lastError ?: IllegalStateException("下载更新失败，请检查网络后重试"))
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

    private fun signingCertSha256Set(info: PackageInfo?): Set<String> {
        if (info == null) return emptySet()
        val sigs = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
            info.signingInfo?.let { si ->
                if (si.hasMultipleSigners()) si.apkContentsSigners else si.signingCertificateHistory
            }
        } else {
            @Suppress("DEPRECATION")
            info.signatures
        } ?: return emptySet()
        return sigs.map { sig ->
            MessageDigest.getInstance("SHA-256")
                .digest(sig.toByteArray())
                .joinToString("") { "%02x".format(it) }
        }.toSet()
    }

    private fun preflightVerifyApk(context: Context, apkFile: File): String? {
        val pm = context.packageManager
        val sigFlag = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
            PackageManager.GET_SIGNING_CERTIFICATES
        } else {
            @Suppress("DEPRECATION")
            PackageManager.GET_SIGNATURES
        }
        @Suppress("DEPRECATION")
        val archiveInfo = pm.getPackageArchiveInfo(apkFile.absolutePath, sigFlag)
            ?: return "安装包解析失败或文件损坏，请重新下载"
        if (archiveInfo.packageName != context.packageName) {
            return "安装包渠道不匹配（包名 ${archiveInfo.packageName} != ${context.packageName}），请下载对应渠道安装包"
        }
        @Suppress("DEPRECATION")
        val installedInfo = runCatching { pm.getPackageInfo(context.packageName, sigFlag) }.getOrNull()
        if (installedInfo != null) {
            val installedCode = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) installedInfo.longVersionCode else @Suppress("DEPRECATION") installedInfo.versionCode.toLong()
            val archiveCode = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) archiveInfo.longVersionCode else @Suppress("DEPRECATION") archiveInfo.versionCode.toLong()
            if (archiveCode < installedCode) {
                return "下载的安装包版本代码 ($archiveCode) 低于当前已安装版本 ($installedCode)，无法覆盖安装"
            }
            val installedCerts = signingCertSha256Set(installedInfo)
            val archiveCerts = signingCertSha256Set(archiveInfo)
            if (installedCerts.isNotEmpty() && archiveCerts.isNotEmpty() && installedCerts.intersect(archiveCerts).isEmpty()) {
                return "新版本签名证书与当前旧测试版不同，请先卸载当前旧版后再安装新版（此后更新可无缝覆盖安装）"
            }
        }
        return null
    }

    fun launchApkInstaller(context: Context, apkFile: File): ApkInstallLaunchResult {
        if (!apkFile.isFile || apkFile.length() <= 0L) {
            return ApkInstallLaunchResult.Failed("安装包文件不存在，请重新下载")
        }
        preflightVerifyApk(context, apkFile)?.let { reason ->
            return ApkInstallLaunchResult.Failed(reason)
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
                // Required by MIUI/HyperOS/ColorOS/HarmonyOS cross-process package installers
                clipData = ClipData.newRawUri("apk", uri)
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
