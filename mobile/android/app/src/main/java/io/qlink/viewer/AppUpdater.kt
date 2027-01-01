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
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.delay
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.withContext
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import org.json.JSONObject
import java.io.BufferedInputStream
import java.io.ByteArrayOutputStream
import java.io.File
import java.io.FileOutputStream
import java.net.HttpURLConnection
import java.net.URL
import java.security.MessageDigest
import java.security.KeyFactory
import java.security.Signature
import java.security.spec.X509EncodedKeySpec
import java.util.Locale
import java.util.concurrent.atomic.AtomicLong
import java.util.concurrent.atomic.AtomicReference
import kotlin.math.max

data class UpdatePlatformAsset(
    val url: String = "",
    val sha256: String = "",
    val size: Long = 0L,
    val minVersion: String = "",
    val signatureHex: String = "",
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
            get() = when {
                totalBytes <= 0L -> null
                downloadedBytes <= 0L -> 0f
                downloadedBytes >= totalBytes -> 1f
                // A rounded Float can equal 1 even when one or more bytes are missing.
                else -> (downloadedBytes.toDouble() / totalBytes.toDouble()).toFloat()
                    .coerceAtMost(Math.nextDown(1f))
            }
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
    internal const val MANUAL_UPDATE = "更新未通过可信发布校验，已保留当前版本和数据。请从 GitHub 官方 Releases 人工核验。"
    internal const val DEFAULT_RELEASE_ROOT_PUBKEY =
        "a31fe0610fffabdd5970c1721163ac68fbaaeac1ddde6485d0c33ddf0fb4fe13"
    private const val RELEASE_ROOT_METADATA = "io.qlink.update.ROOT_PUBLIC_KEY"
    private const val MAX_UPDATE_BYTES = 8L * 1024L * 1024L * 1024L
    private const val MIN_UPDATE_BYTES = 100_000L
    private val updateAttempt = AtomicLong(0)
    private val downloadMutex = Mutex()
    private val authorizedApk = AtomicReference<AuthorizedApk?>(null)
    private data class AuthorizedApk(val attempt: Long, val path: String, val proof: VerifiedAndroidUpdate)
    internal data class VerifiedAndroidUpdate(val version: String, val fileName: String, val url: String, val sha256: String, val size: Long)
    private data class StrictVersion(val core: List<Int>, val rank: Int, val dev: Boolean)

    private fun strictVersion(raw: String): StrictVersion? {
        val clean = raw.trim().removePrefix("v").removePrefix("V")
        val match = Regex("(0|[1-9][0-9]{0,8})[.](0|[1-9][0-9]{0,8})[.](0|[1-9][0-9]{0,8})(-dev([1-9][0-9]{0,8})?)?").matchEntire(clean) ?: return null
        val fields = (1..3).map { match.groupValues[it].toInt() }
        val dev = match.groupValues[4].isNotEmpty()
        return StrictVersion(fields, if (dev) match.groupValues[5].toIntOrNull() ?: 0 else Int.MAX_VALUE, dev)
    }
    private fun strictCompare(a: StrictVersion, b: StrictVersion): Int {
        for (i in 0..2) if (a.core[i] != b.core[i]) return a.core[i].compareTo(b.core[i])
        return a.rank.compareTo(b.rank)
    }
    private fun String.hasHexLength(n: Int) = length == n && all { it in '0'..'9' || it in 'a'..'f' || it in 'A'..'F' }
    private fun String.hexBytes() = chunked(2).map { it.toInt(16).toByte() }.toByteArray()

    internal fun resolveReleaseRoot(raw: String?): String {
        val trimmed = raw?.trim().orEmpty()
        return if (trimmed.isEmpty()) DEFAULT_RELEASE_ROOT_PUBKEY else trimmed
    }

    // The trust anchor MUST come from the signed installed APK's manifest;
    // never learn it from an update server or an untrusted download.
    private fun embeddedReleaseRoot(context: Context): String = runCatching {
        @Suppress("DEPRECATION")
        val raw = context.packageManager.getApplicationInfo(context.packageName, PackageManager.GET_META_DATA)
            .metaData?.getString(RELEASE_ROOT_METADATA)
        resolveReleaseRoot(raw)
    }.getOrDefault(DEFAULT_RELEASE_ROOT_PUBKEY)
    private fun trustedCurrentVersion(context: Context): String = runCatching {
        @Suppress("DEPRECATION")
        context.packageManager.getPackageInfo(context.packageName, 0).versionName.orEmpty()
    }.getOrDefault("")

    // Uses the existing Qlink offline Ed25519 manifest tuple. Provider support
    // varies on older Android; no provider/key/valid signature means manual only.
    internal fun verifyReleaseProof(asset: UpdatePlatformAsset, manifestVersion: String, currentVersion: String,
                                    channel: String, rootHex: String?): VerifiedAndroidUpdate? {
        val current = strictVersion(currentVersion) ?: return null
        val target = strictVersion(manifestVersion) ?: return null
        val minimum = strictVersion(asset.minVersion) ?: return null
        if (channel !in setOf("prod", "dev") || current.dev != (channel == "dev") || target.dev != current.dev
            || strictCompare(target, current) <= 0 || strictCompare(current, minimum) < 0 || strictCompare(target, minimum) < 0) return null
        val version = manifestVersion.trim().removePrefix("v").removePrefix("V")
        val prefix = if (channel == "dev") "Qlink-Dev" else "Qlink"
        val name = "$prefix-Android-$version.apk"
        val exact = "https://github.com/Bireo/Qlink/releases/download/v$version/$name"
        val latest = "https://github.com/Bireo/Qlink/releases/latest/download/$name"
        if ((asset.url != exact && !(channel == "prod" && asset.url == latest))
            || asset.size !in MIN_UPDATE_BYTES..MAX_UPDATE_BYTES || !asset.sha256.hasHexLength(64)
            || !asset.signatureHex.hasHexLength(128) || rootHex?.hasHexLength(64) != true) return null
        val root = rootHex ?: return null
        val sha = asset.sha256.lowercase(Locale.ROOT)
        val authorized = runCatching {
            val key = KeyFactory.getInstance("Ed25519").generatePublic(X509EncodedKeySpec("302a300506032b6570032100".hexBytes() + root.hexBytes()))
            val signed = "QLINK-UPDATE-V2\n${manifestVersion.trim()}\n$name\n$sha\n${asset.minVersion.trim()}".toByteArray(Charsets.UTF_8)
            Signature.getInstance("Ed25519").run { initVerify(key); update(signed); verify(asset.signatureHex.hexBytes()) }
        }.getOrDefault(false)
        return if (authorized) VerifiedAndroidUpdate(version, name, exact, sha, asset.size) else null
    }

    private const val UPDATES_SUBDIR = "updates"
    private const val MAX_REDIRECTS = 5
    private const val MAX_DOWNLOAD_RETRIES = 3
    internal const val PROD_MANIFEST_URL = "https://github.com/Bireo/Qlink/releases/latest/download/update-manifest.json"
    private const val MAX_MANIFEST_BYTES = 2 * 1024 * 1024

    internal fun isOfficialGitHubReleaseUrl(url: String): Boolean {
        val canonical = url.trim()
        if (!canonical.startsWith("https://github.com/Bireo/Qlink/releases/")) return false
        val path = canonical.substringAfter("/releases/")
        if (!path.matches(Regex("(latest/download|download/v[0-9][0-9A-Za-z.-]*)/[A-Za-z0-9_.-]+"))) return false
        return !path.contains("..")
    }

    internal fun matchesResumeRange(header: String?, offset: Long, size: Long): Boolean {
        if (offset <= 0L || offset >= size) return false
        return header?.trim()?.equals("bytes $offset-${size - 1}/$size", ignoreCase = true) == true
    }

    internal fun isRejectedBinaryContentType(contentType: String?): Boolean {
        val mediaType = contentType?.substringBefore(';')?.trim()?.lowercase().orEmpty()
        return mediaType == "text/html" || mediaType == "application/json"
    }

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

    fun parseManifestJson(text: String): UpdateManifest? {
        val obj = runCatching { JSONObject(text) }.getOrNull() ?: return null
        val version = obj.optString("version", "").trim()
        if (version.isEmpty()) return null
        val notes = obj.optString("notes", "").trim().ifEmpty { "性能优化与体验升级" }
        // The existing signature tuple does not sign mandatory/notes metadata.
        val mandatory = false
        val androidObj = obj.optJSONObject("platforms")?.optJSONObject("android") ?: obj.optJSONObject("android")
        val rawUrl = androidObj?.optString("url", "")?.trim().orEmpty()
        val resolvedUrl = resolveAssetUrl(rawUrl, version)
        if (!isOfficialGitHubReleaseUrl(resolvedUrl)) return null
        val sha256 = androidObj?.optString("sha256", "")?.trim().orEmpty()
        val size = (androidObj?.opt("size") as? Number)?.let { n -> n.toLong().takeIf { n.toDouble() == it.toDouble() && it >= 0L } } ?: 0L
        return UpdateManifest(
            version = version,
            notes = notes,
            mandatory = mandatory,
            android = UpdatePlatformAsset(url = resolvedUrl, sha256 = sha256, size = size,
                minVersion = obj.optString("min_version", "").trim(),
                signatureHex = androidObj?.optString("ed25519_sig", "")?.trim()?.ifEmpty { obj.optString("ed25519_sig", "").trim() } ?: obj.optString("ed25519_sig", "").trim()),
        )
    }

    internal fun resolveAssetUrl(rawUrl: String, version: String): String {
        val parsed = strictVersion(version) ?: return ""
        val v = version.trim().removePrefix("v").removePrefix("V")
        val prefix = if (parsed.dev) "Qlink-Dev" else "Qlink"
        val expected = "$prefix-Android-$v.apk"
        val url = "https://github.com/Bireo/Qlink/releases/download/v$v/$expected"
        return when (rawUrl.trim()) {
            "", "/downloads/$expected", url -> url
            "https://github.com/Bireo/Qlink/releases/latest/download/$expected" ->
                if (!parsed.dev) url else ""
            else -> ""
        }
    }

    suspend fun fetchLatestUpdate(): UpdateManifest = withContext(Dispatchers.IO) {
        // Only the published manifest carries the signature, digest and minimum version.
        val text = httpGetText(PROD_MANIFEST_URL)
        val manifest = parseManifestJson(text) ?: throw IllegalStateException(MANUAL_UPDATE)
        if (strictVersion(manifest.version)?.dev != BuildConfig.IS_DEV_CHANNEL) {
            return@withContext UpdateManifest(version = "", notes = "当前通道暂无新版本", mandatory = false, android = null)
        }
        manifest
    }

    private suspend fun httpGetText(
        urlStr: String,
        connectTimeoutMs: Int = 10_000,
        readTimeoutMs: Int = 12_000,
    ): String {
        val activeConn = AtomicReference<HttpURLConnection?>(null)
        val job = currentCoroutineContext()[Job]
        val cancelHandle = job?.invokeOnCompletion { cause ->
            if (cause != null) {
                runCatching { activeConn.getAndSet(null)?.disconnect() }
            }
        }
        try {
            val conn = openFollowedConnection(
                initialUrl = urlStr,
                connectTimeoutMs = connectTimeoutMs,
                readTimeoutMs = readTimeoutMs,
                activeConnRef = activeConn,
                isCancelled = { job?.isActive == false },
            )
            try {
                val code = conn.responseCode
                if (code != 200) throw HubHttpException(code, "请求更新清单失败 (HTTP $code)")
                if (conn.contentLengthLong > MAX_MANIFEST_BYTES) throw IllegalStateException(MANUAL_UPDATE)
                val body = ByteArrayOutputStream()
                conn.inputStream.use { input ->
                    val buf = ByteArray(8192)
                    while (true) {
                        currentCoroutineContext().ensureActive()
                        val n = input.read(buf)
                        if (n == -1) break
                        if (n > MAX_MANIFEST_BYTES - body.size()) throw IllegalStateException(MANUAL_UPDATE)
                        body.write(buf, 0, n)
                    }
                }
                return body.toString(Charsets.UTF_8.name())
            } finally {
                activeConn.compareAndSet(conn, null)
                runCatching { conn.disconnect() }
            }
        } finally {
            cancelHandle?.dispose()
        }
    }

    internal fun isAllowedArtifactTransport(raw: String): Boolean = runCatching {
        val u = URL(raw)
        if (u.protocol != "https" || u.userInfo != null || (u.port != -1 && u.port != 443)) return@runCatching false
        val host = u.host.lowercase(Locale.ROOT)
        if (host == "github.com") return@runCatching isOfficialGitHubReleaseUrl(raw)
        host in setOf("objects.githubusercontent.com", "release-assets.githubusercontent.com", "github-releases.githubusercontent.com")
    }.getOrDefault(false)

    private fun openFollowedConnection(
        initialUrl: String,
        connectTimeoutMs: Int,
        readTimeoutMs: Int,
        rangeStartBytes: Long = 0L,
        activeConnRef: AtomicReference<HttpURLConnection?>? = null,
        isCancelled: () -> Boolean = { false },
    ): HttpURLConnection {
        if (!isOfficialGitHubReleaseUrl(initialUrl)) throw IllegalStateException(MANUAL_UPDATE)
        var currentUrl = initialUrl
        for (hop in 0..MAX_REDIRECTS) {
            if (!isAllowedArtifactTransport(currentUrl)) throw IllegalStateException(MANUAL_UPDATE)
            if (isCancelled()) throw CancellationException("Request cancelled")
            val conn = (URL(currentUrl).openConnection() as HttpURLConnection).apply {
                requestMethod = "GET"
                instanceFollowRedirects = false
                connectTimeout = connectTimeoutMs
                readTimeout = readTimeoutMs
                setRequestProperty("Accept", "*/*")
                setRequestProperty("Accept-Encoding", "identity")
                setRequestProperty("User-Agent", "Qlink-Android-Updater")
                if (rangeStartBytes > 0L) setRequestProperty("Range", "bytes=$rangeStartBytes-")
            }
            activeConnRef?.set(conn)
            try {
                if (isCancelled()) {
                    throw CancellationException("Request cancelled")
                }
                val code = conn.responseCode
                if (code in setOf(301, 302, 303, 307, 308)) {
                    val loc = conn.getHeaderField("Location")?.trim().orEmpty()
                    activeConnRef?.compareAndSet(conn, null)
                    conn.disconnect()
                    if (loc.isEmpty()) throw IllegalStateException("下载重定向地址为空")
                    currentUrl = URL(URL(currentUrl), loc).toString()
                    continue
                }
                return conn
            } catch (t: Throwable) {
                activeConnRef?.compareAndSet(conn, null)
                runCatching { conn.disconnect() }
                throw t
            }
        }
        throw IllegalStateException("下载重定向次数过多")
    }

    suspend fun downloadAndVerifyApk(
        context: Context,
        asset: UpdatePlatformAsset,
        version: String,
        onState: (UpdateDownloadState) -> Unit,
    ): File = withContext(Dispatchers.IO) { downloadMutex.withLock {
        val attempt = updateAttempt.incrementAndGet()
        authorizedApk.set(null)
        val proof = verifyReleaseProof(asset, version, trustedCurrentVersion(context), BuildConfig.QLINK_CHANNEL,
            embeddedReleaseRoot(context)) ?: throw IllegalStateException(MANUAL_UPDATE)
        val updatesDir = File(context.cacheDir, UPDATES_SUBDIR).apply { mkdirs() }
        // A different signed digest is a different cache artifact. Do not erase
        // an APK which may still be read by the OS installer from a prior handoff.
        val cacheName = proof.fileName.removeSuffix(".apk") + "-" + proof.sha256 + ".apk"
        val finalFile = File(updatesDir, cacheName)
        val partFile = File(updatesDir, cacheName + ".part")
        fun acceptVerifiedFile(file: File): File {
            if (updateAttempt.get() != attempt || file.length() != proof.size || !computeSha256Hex(file).equals(proof.sha256, true))
                throw IllegalStateException(MANUAL_UPDATE)
            preflightVerifyApk(context, file, proof.version)?.let { throw IllegalStateException(it) }
            val receipt = AuthorizedApk(attempt, file.canonicalPath, proof)
            authorizedApk.set(receipt)
            if (updateAttempt.get() != attempt) {
                authorizedApk.compareAndSet(receipt, null)
                throw IllegalStateException(MANUAL_UPDATE)
            }
            return file
        }

        // Reuse already-downloaded APK when SHA-256 matches
        if (finalFile.isFile && finalFile.length() == proof.size) {
            onState(UpdateDownloadState.Verifying)
            val existingHash = computeSha256Hex(finalFile)
            if (existingHash.equals(proof.sha256, ignoreCase = true)) {
                return@withContext acceptVerifiedFile(finalFile)
            }
            runCatching { finalFile.delete() }
        }

        val initialExisting = if (partFile.isFile && partFile.length() > 0L) partFile.length() else 0L
        val initialShownBytes = if (asset.size > 0L && initialExisting >= asset.size) 0L else initialExisting
        onState(UpdateDownloadState.Downloading(initialShownBytes, asset.size.coerceAtLeast(0L)))

        var lastError: Throwable? = null
        var attemptsLeft = MAX_DOWNLOAD_RETRIES
        var attemptNum = 0
        var retried416 = false
        var retriedCleanSha = false

        while (attemptsLeft > 0) {
            attemptsLeft--
            attemptNum++
            currentCoroutineContext().ensureActive()

            val existingBytes = if (partFile.isFile && partFile.length() > 0L) partFile.length() else 0L
            val resumeOffset = if (asset.size > 0L && existingBytes >= asset.size) 0L else existingBytes
            if (resumeOffset == 0L && partFile.exists()) {
                runCatching { partFile.delete() }
            }

            val activeConn = AtomicReference<HttpURLConnection?>(null)
            val job = currentCoroutineContext()[Job]
            val cancelHandle = job?.invokeOnCompletion { cause ->
                if (cause != null) {
                    runCatching { activeConn.getAndSet(null)?.disconnect() }
                }
            }
            var conn: HttpURLConnection? = null
            try {
                conn = openFollowedConnection(
                    initialUrl = proof.url,
                    connectTimeoutMs = 20_000,
                    readTimeoutMs = 45_000,
                    rangeStartBytes = resumeOffset,
                    activeConnRef = activeConn,
                    isCancelled = { job?.isActive == false },
                )
                val code = conn.responseCode
                if (code == 416) {
                    // Range not satisfiable -> clean partial file and retry from 0
                    runCatching { partFile.delete() }
                    if (!retried416) {
                        retried416 = true
                        attemptsLeft++
                    }
                    continue
                }
                if (code != 200 && code != 206) {
                    throw IllegalStateException("下载安装包失败 (HTTP $code)")
                }
                if (isRejectedBinaryContentType(conn.contentType)) {
                    throw IllegalStateException("下载线路返回非安装包内容 (${conn.contentType})")
                }

                val isResumed = code == 206
                if (isResumed && !matchesResumeRange(conn.getHeaderField("Content-Range"), resumeOffset, proof.size)) {
                    runCatching { partFile.delete() }
                    throw IllegalStateException("断点续传响应区间不匹配")
                }
                val baseOffset = if (isResumed) resumeOffset else 0L
                val respLen = conn.contentLengthLong.takeIf { it > 0L } ?: 0L
                if (baseOffset > proof.size || (respLen > 0L && respLen != proof.size - baseOffset))
                    throw IllegalStateException(MANUAL_UPDATE)
                val totalLen = proof.size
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
                            if (downloaded > proof.size - read || updateAttempt.get() != attempt) throw IllegalStateException(MANUAL_UPDATE)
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
                if (downloaded != proof.size) throw IllegalStateException(MANUAL_UPDATE)

                onState(UpdateDownloadState.Verifying)
                val actualHash = computeSha256Hex(partFile)
                val expectedHash = proof.sha256
                if (!actualHash.equals(expectedHash, ignoreCase = true)) {
                    runCatching { partFile.delete() }
                    if (isResumed && !retriedCleanSha) {
                        retriedCleanSha = true
                        attemptsLeft++
                        continue
                    }
                    throw IllegalStateException("安装包 SHA-256 校验失败，请重试下载")
                }

                if (finalFile.exists()) runCatching { finalFile.delete() }
                if (!partFile.renameTo(finalFile)) {
                    partFile.copyTo(finalFile, overwrite = true)
                    runCatching { partFile.delete() }
                }
                return@withContext acceptVerifiedFile(finalFile)
            } catch (t: Throwable) {
                if (t is CancellationException) throw t
                lastError = t
                if (attemptsLeft > 0) {
                    delay(1_200L * attemptNum)
                }
            } finally {
                cancelHandle?.dispose()
                conn?.let {
                    activeConn.compareAndSet(it, null)
                    runCatching { it.disconnect() }
                }
            }
        }
        throw (lastError ?: IllegalStateException("下载更新失败，请检查网络后重试"))
    } }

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

    private fun preflightVerifyApk(context: Context, apkFile: File, expectedVersion: String): String? {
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
        val archiveVersion = archiveInfo.versionName.orEmpty().trim().removePrefix("v").removePrefix("V")
        if (archiveVersion != expectedVersion) return MANUAL_UPDATE
        @Suppress("DEPRECATION")
        val installedInfo = runCatching { pm.getPackageInfo(context.packageName, sigFlag) }.getOrNull() ?: return MANUAL_UPDATE
        val installedCode = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) installedInfo.longVersionCode else @Suppress("DEPRECATION") installedInfo.versionCode.toLong()
        val archiveCode = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) archiveInfo.longVersionCode else @Suppress("DEPRECATION") archiveInfo.versionCode.toLong()
        if (archiveCode < installedCode) return MANUAL_UPDATE
        fun currentSigners(info: PackageInfo): Set<String> {
            val sigs = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) info.signingInfo?.apkContentsSigners else @Suppress("DEPRECATION") info.signatures
            return sigs.orEmpty().map { sig -> MessageDigest.getInstance("SHA-256").digest(sig.toByteArray()).joinToString("") { "%02x".format(it) } }.toSet()
        }
        val installedCurrent = currentSigners(installedInfo)
        val archiveCurrent = currentSigners(archiveInfo)
        val validLineage = Build.VERSION.SDK_INT >= Build.VERSION_CODES.P && installedCurrent.size == 1 && archiveCurrent.size == 1
            && archiveInfo.signingInfo?.hasPastSigningCertificates() == true
            && signingCertSha256Set(archiveInfo).containsAll(installedCurrent + archiveCurrent)
        if (installedCurrent.isEmpty() || archiveCurrent.isEmpty() || (installedCurrent != archiveCurrent && !validLineage)) {
            return "安装包签名与当前版本不兼容。请保留旧版和数据，不要卸载；从 GitHub 官方 Releases 人工核验。"
        }
        return null
    }

    fun launchApkInstaller(context: Context, apkFile: File): ApkInstallLaunchResult {
        if (!apkFile.isFile || apkFile.length() <= 0L) {
            return ApkInstallLaunchResult.Failed("安装包文件不存在，请重新下载")
        }
        // Revalidate the exact in-process publisher-authorized file before OS handoff.
        val authorization = authorizedApk.get()
        if (authorization == null || authorization.attempt != updateAttempt.get() || !runCatching { apkFile.canonicalPath == authorization.path
                && apkFile.length() == authorization.proof.size
                && computeSha256Hex(apkFile).equals(authorization.proof.sha256, true)
                && isNewerVersion(authorization.proof.version, trustedCurrentVersion(context)) }.getOrDefault(false)) {
            return ApkInstallLaunchResult.Failed(MANUAL_UPDATE)
        }
        preflightVerifyApk(context, apkFile, authorization.proof.version)?.let { reason -> return ApkInstallLaunchResult.Failed(reason) }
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
