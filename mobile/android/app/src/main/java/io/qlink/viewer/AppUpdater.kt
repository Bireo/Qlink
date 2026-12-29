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
import kotlinx.coroutines.async
import kotlinx.coroutines.awaitAll
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.delay
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull
import org.json.JSONObject
import java.io.BufferedInputStream
import java.io.BufferedReader
import java.io.File
import java.io.FileOutputStream
import java.io.InputStreamReader
import java.net.HttpURLConnection
import java.net.URL
import java.security.MessageDigest
import java.util.concurrent.atomic.AtomicReference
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
    private const val OFFICIAL_GITHUB_REPO_PREFIX = "https://github.com/Bireo/Qlink/"
    private const val PROD_MANIFEST_URL = "https://github.com/Bireo/Qlink/releases/latest/download/update-manifest.json"
    private const val DIRECT_FAST_THRESHOLD_MS = 450L
    private const val PROBE_TIMEOUT_MS = 2_500
    private const val PROBE_RANGE_BYTES = 65_535L
    private const val SLOW_FAILOVER_MIN_ELAPSED_MS = 6_000L
    private const val SLOW_FAILOVER_WINDOW_MS = 5_000L
    private const val SLOW_FAILOVER_MIN_BPS = 150L * 1024L

    internal val GITHUB_MIRROR_PREFIXES = listOf(
        "https://edgeone.gh-proxy.org/",
        "https://ghproxy.net/",
        "https://gh-proxy.org/",
        "https://v6.gh-proxy.org/",
        "https://gh-proxy.com/",
        "https://hk.gh-proxy.org/",
    )

    private class SlowRouteException(message: String) : IllegalStateException(message)

    internal fun isOfficialGitHubReleaseUrl(url: String): Boolean {
        return url.trim().startsWith(OFFICIAL_GITHUB_REPO_PREFIX)
    }

    internal fun buildMirrorCandidates(canonicalUrl: String): List<String> {
        val trimmed = canonicalUrl.trim()
        if (trimmed.isEmpty()) return emptyList()
        if (!isOfficialGitHubReleaseUrl(trimmed)) return listOf(trimmed)
        return buildList(1 + GITHUB_MIRROR_PREFIXES.size) {
            add(trimmed)
            for (prefix in GITHUB_MIRROR_PREFIXES) {
                add("$prefix$trimmed")
            }
        }
    }

    internal fun rankDownloadRoutes(
        canonicalUrl: String,
        probeResults: Map<String, Long?>,
    ): List<String> {
        val candidates = buildMirrorCandidates(canonicalUrl)
        if (candidates.size <= 1) return candidates

        val direct = candidates.first()
        val mirrors = candidates.drop(1)
        val directMs = probeResults[direct]?.takeIf { it >= 0L }
        val ranked = LinkedHashSet<String>(candidates.size)

        if (directMs != null && directMs <= DIRECT_FAST_THRESHOLD_MS) {
            ranked.add(direct)
            mirrors
                .mapNotNull { url -> probeResults[url]?.takeIf { it >= 0L }?.let { url to it } }
                .sortedBy { it.second }
                .forEach { ranked.add(it.first) }
            mirrors.filter { it !in probeResults }.forEach { ranked.add(it) }
            mirrors.forEach { ranked.add(it) }
        } else {
            candidates
                .mapNotNull { url -> probeResults[url]?.takeIf { it >= 0L }?.let { url to it } }
                .sortedBy { it.second }
                .forEach { ranked.add(it.first) }
            mirrors.filter { it !in probeResults }.forEach { ranked.add(it) }
            mirrors.forEach { ranked.add(it) }
            ranked.add(direct)
        }
        return ranked.toList()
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

    fun parseManifestJson(
        text: String,
        baseHttp: String,
        requireOfficialProdUrl: Boolean = false,
    ): UpdateManifest? {
        val obj = runCatching { JSONObject(text) }.getOrNull() ?: return null
        val version = obj.optString("version", "").trim()
        if (version.isEmpty()) return null
        val notes = obj.optString("notes", "").trim().ifEmpty { "性能优化与体验升级" }
        val mandatory = obj.optBoolean("mandatory", false)
        val androidObj = obj.optJSONObject("android")
        val rawUrl = androidObj?.optString("url", "")?.trim().orEmpty()
        if (
            requireOfficialProdUrl &&
            rawUrl.isNotEmpty() &&
            !isOfficialGitHubReleaseUrl(rawUrl) &&
            !rawUrl.startsWith("/downloads/")
        ) {
            return null
        }
        val resolvedUrl = resolveAssetUrl(rawUrl, baseHttp, version)
        if (requireOfficialProdUrl && !isOfficialGitHubReleaseUrl(resolvedUrl)) {
            return null
        }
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
        val trimmed = rawUrl.trim()
        val ghFallback = "https://github.com/Bireo/Qlink/releases/download/v$version/Qlink-Android-$version.apk"
        // Hard rule: installers download strictly from GitHub Releases (never Aliyun /downloads/).
        return when {
            (trimmed.startsWith("http://") || trimmed.startsWith("https://")) && !trimmed.contains("/downloads/") -> trimmed
            trimmed.startsWith("/downloads/") -> {
                val file = trimmed.removePrefix("/downloads/").trimStart('/')
                if (file.isNotEmpty()) "https://github.com/Bireo/Qlink/releases/download/v$version/$file" else ghFallback
            }
            else -> ghFallback
        }
    }

    suspend fun fetchLatestUpdate(hubHttp: String): UpdateManifest = withContext(Dispatchers.IO) {
        val base = HubAccountClient.normalizeHttp(hubHttp)
        if (BuildConfig.IS_DEV_CHANNEL) {
            runCatching {
                val text = httpGetText("$base/api/update/dev")
                parseManifestJson(text, base)?.let { return@withContext it }
            }
            return@withContext UpdateManifest(version = "", notes = "当前无 Dev 通道新版本", mandatory = false, android = null)
        }
        // Hard rule: production OTA races official GitHub Releases + verified public HTTPS mirrors
        // + official GitHub Releases REST API fallback (zero Aliyun traffic).
        val candidates = buildMirrorCandidates(PROD_MANIFEST_URL)
        fetchProdManifestRaced(candidates, base)?.let { return@withContext it }
        runCatching {
            val apiText = httpGetText(
                "https://api.github.com/repos/Bireo/Qlink/releases/latest",
                connectTimeoutMs = 8_000,
                readTimeoutMs = 10_000,
            )
            val obj = JSONObject(apiText)
            val ver = obj.optString("tag_name", "").trim().removePrefix("v").removePrefix("V")
            if (ver.isNotEmpty()) {
                val notes = obj.optString("body", "").trim().ifEmpty { "性能优化与体验升级" }
                val assets = obj.optJSONArray("assets")
                var apkUrl = ""
                var apkSize = 0L
                if (assets != null) {
                    for (i in 0 until assets.length()) {
                        val a = assets.optJSONObject(i) ?: continue
                        val name = a.optString("name", "").lowercase(java.util.Locale.US)
                        if (name.startsWith("qlink-android-") && name.endsWith(".apk")) {
                            apkUrl = a.optString("browser_download_url", "").trim()
                            apkSize = a.optLong("size", 0L).coerceAtLeast(0L)
                            break
                        }
                    }
                }
                if (apkUrl.isNotEmpty() && isOfficialGitHubReleaseUrl(apkUrl)) {
                    return@withContext UpdateManifest(
                        version = ver,
                        notes = notes,
                        mandatory = false,
                        android = UpdatePlatformAsset(url = apkUrl, sha256 = "", size = apkSize),
                    )
                }
            }
        }.onFailure {
            if (it is CancellationException) throw it
        }
        throw IllegalStateException("无法连接 GitHub 更新源，请检查网络后重试")
    }

    private suspend fun fetchProdManifestRaced(
        candidates: List<String>,
        baseHttp: String,
    ): UpdateManifest? = coroutineScope {
        if (candidates.isEmpty()) return@coroutineScope null
        val results = Channel<UpdateManifest?>(candidates.size)
        val jobs = candidates.map { url ->
            launch(Dispatchers.IO) {
                var manifest: UpdateManifest? = null
                try {
                    val text = httpGetText(url, connectTimeoutMs = 6_000, readTimeoutMs = 8_000)
                    manifest = parseManifestJson(text, baseHttp, requireOfficialProdUrl = true)
                } catch (e: CancellationException) {
                    throw e
                } catch (_: Throwable) {
                    manifest = null
                } finally {
                    results.trySend(manifest)
                }
            }
        }
        try {
            repeat(candidates.size) {
                val manifest = results.receive()
                if (manifest != null) {
                    jobs.forEach { it.cancel() }
                    return@coroutineScope manifest
                }
            }
            null
        } finally {
            jobs.forEach { it.cancel() }
            results.close()
        }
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
                val stream = if (code in 200..299) conn.inputStream else conn.errorStream
                val body = stream?.let { BufferedReader(InputStreamReader(it, Charsets.UTF_8)).readText() }.orEmpty()
                if (code !in 200..299) {
                    throw HubHttpException(code, "请求更新清单失败 (HTTP $code)")
                }
                return body
            } finally {
                activeConn.compareAndSet(conn, null)
                runCatching { conn.disconnect() }
            }
        } finally {
            cancelHandle?.dispose()
        }
    }

    private suspend fun probeDownloadRoutes(canonicalUrl: String): Map<String, Long?> {
        val candidates = buildMirrorCandidates(canonicalUrl)
        if (candidates.size <= 1) return emptyMap()
        // Probe Direct GitHub + top 3 mirrors concurrently within 2.5s budget
        val probeTargets = candidates.take(4)
        return coroutineScope {
            probeTargets.map { url ->
                async(Dispatchers.IO) {
                    url to probeRoute64KiB(url)
                }
            }.awaitAll().toMap()
        }
    }

    private suspend fun probeRoute64KiB(url: String): Long? {
        return withTimeoutOrNull(PROBE_TIMEOUT_MS.toLong()) {
            val activeConn = AtomicReference<HttpURLConnection?>(null)
            val job = currentCoroutineContext()[Job]
            val cancelHandle = job?.invokeOnCompletion { cause ->
                if (cause != null) {
                    runCatching { activeConn.getAndSet(null)?.disconnect() }
                }
            }
            try {
                val startNs = System.nanoTime()
                val conn = openFollowedConnection(
                    initialUrl = url,
                    connectTimeoutMs = PROBE_TIMEOUT_MS,
                    readTimeoutMs = PROBE_TIMEOUT_MS,
                    rangeStartBytes = 0L,
                    rangeEndBytes = PROBE_RANGE_BYTES,
                    connectionClose = true,
                    activeConnRef = activeConn,
                    isCancelled = { job?.isActive == false },
                )
                try {
                    val code = conn.responseCode
                    if (code != 200 && code != 206) return@withTimeoutOrNull null
                    if (isRejectedBinaryContentType(conn.contentType)) return@withTimeoutOrNull null
                    val buf = ByteArray(16 * 1024)
                    var totalRead = 0
                    conn.inputStream.use { input ->
                        while (totalRead < 65_536) {
                            currentCoroutineContext().ensureActive()
                            val toRead = minOf(buf.size, 65_536 - totalRead)
                            val n = input.read(buf, 0, toRead)
                            if (n < 0) break
                            totalRead += n
                        }
                    }
                    if (totalRead <= 0) return@withTimeoutOrNull null
                    ((System.nanoTime() - startNs) / 1_000_000L).coerceAtLeast(1L)
                } finally {
                    activeConn.compareAndSet(conn, null)
                    runCatching { conn.disconnect() }
                }
            } catch (e: CancellationException) {
                throw e
            } catch (_: Throwable) {
                currentCoroutineContext().ensureActive()
                null
            } finally {
                cancelHandle?.dispose()
            }
        }
    }

    private fun openFollowedConnection(
        initialUrl: String,
        connectTimeoutMs: Int,
        readTimeoutMs: Int,
        rangeStartBytes: Long = 0L,
        rangeEndBytes: Long? = null,
        connectionClose: Boolean = false,
        activeConnRef: AtomicReference<HttpURLConnection?>? = null,
        isCancelled: () -> Boolean = { false },
    ): HttpURLConnection {
        var currentUrl = initialUrl
        for (hop in 0..MAX_REDIRECTS) {
            if (isCancelled()) throw CancellationException("Request cancelled")
            val conn = (URL(currentUrl).openConnection() as HttpURLConnection).apply {
                requestMethod = "GET"
                instanceFollowRedirects = false
                connectTimeout = connectTimeoutMs
                readTimeout = readTimeoutMs
                setRequestProperty("Accept", "*/*")
                setRequestProperty("Accept-Encoding", "identity")
                setRequestProperty("User-Agent", "Qlink-Android-Updater")
                if (connectionClose) {
                    setRequestProperty("Connection", "close")
                }
                when {
                    rangeEndBytes != null -> setRequestProperty("Range", "bytes=$rangeStartBytes-$rangeEndBytes")
                    rangeStartBytes > 0L -> setRequestProperty("Range", "bytes=$rangeStartBytes-")
                }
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

        val initialExisting = if (partFile.isFile && partFile.length() > 0L) partFile.length() else 0L
        val initialShownBytes = if (asset.size > 0L && initialExisting >= asset.size) 0L else initialExisting
        onState(UpdateDownloadState.Downloading(initialShownBytes, asset.size.coerceAtLeast(0L)))

        // Run parallel 2.5s 64 KiB Range probe on Direct GitHub + top 3 mirrors, then rank routes
        val probeResults = probeDownloadRoutes(asset.url)
        val rankedRoutes = rankDownloadRoutes(asset.url, probeResults)
            .ifEmpty { listOf(asset.url) }

        var lastError: Throwable? = null
        val singleRouteMode = rankedRoutes.size == 1

        for ((routeIndex, routeUrl) in rankedRoutes.withIndex()) {
            val hasNextRoute = routeIndex < rankedRoutes.lastIndex
            var attemptsLeft = when {
                singleRouteMode -> MAX_DOWNLOAD_RETRIES
                !hasNextRoute -> 2
                else -> 1
            }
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
                var wasResumed = false
                try {
                    conn = openFollowedConnection(
                        initialUrl = routeUrl,
                        connectTimeoutMs = if (hasNextRoute) 8_000 else 20_000,
                        readTimeoutMs = if (hasNextRoute) 10_000 else 45_000,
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
                    if (code !in 200..299) {
                        throw IllegalStateException("下载安装包失败 (HTTP $code)")
                    }
                    if (isRejectedBinaryContentType(conn.contentType)) {
                        throw IllegalStateException("下载线路返回非安装包内容 (${conn.contentType})")
                    }

                    val isResumed = (code == 206 && resumeOffset > 0L)
                    if (isResumed) {
                        val contentRange = conn.getHeaderField("Content-Range")?.trim().orEmpty()
                        if (contentRange.isNotEmpty() && !contentRange.startsWith("bytes $resumeOffset-", ignoreCase = true)) {
                            throw IllegalStateException("断点续传响应区间不匹配")
                        }
                    }
                    wasResumed = isResumed
                    val baseOffset = if (isResumed) resumeOffset else 0L
                    val respLen = conn.contentLengthLong.takeIf { it > 0L } ?: 0L
                    val totalLen = when {
                        isResumed && respLen > 0L -> baseOffset + respLen
                        !isResumed && respLen > 0L -> respLen
                        else -> asset.size.coerceAtLeast(0L)
                    }
                    var downloaded = baseOffset
                    var routeBytes = 0L
                    val routeStartMs = System.nanoTime() / 1_000_000L
                    val speedSamples = ArrayDeque<Pair<Long, Long>>()
                    speedSamples.addLast(routeStartMs to 0L)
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
                                routeBytes += read

                                val nowNs = System.nanoTime()
                                if (nowNs - lastNotifyNs >= 80_000_000L || (totalLen > 0L && downloaded >= totalLen)) {
                                    lastNotifyNs = nowNs
                                    onState(UpdateDownloadState.Downloading(downloaded, totalLen))
                                }

                                // Mid-download slow-speed/stall failover when fallback routes remain
                                if (hasNextRoute && (totalLen <= 0L || downloaded < totalLen)) {
                                    val nowMs = nowNs / 1_000_000L
                                    if (speedSamples.isEmpty() || nowMs - speedSamples.last().first >= 250L) {
                                        speedSamples.addLast(nowMs to routeBytes)
                                    }
                                    while (speedSamples.size >= 2 && nowMs - speedSamples[1].first >= SLOW_FAILOVER_WINDOW_MS) {
                                        speedSamples.removeFirst()
                                    }
                                    val elapsedMs = nowMs - routeStartMs
                                    if (elapsedMs >= SLOW_FAILOVER_MIN_ELAPSED_MS) {
                                        val anchor = speedSamples.first()
                                        val windowMs = nowMs - anchor.first
                                        if (windowMs >= SLOW_FAILOVER_WINDOW_MS) {
                                            val windowBytes = routeBytes - anchor.second
                                            val recentBps = (windowBytes * 1_000L) / windowMs
                                            if (recentBps < SLOW_FAILOVER_MIN_BPS) {
                                                output.flush()
                                                throw SlowRouteException(
                                                    "线路速度过慢 (${formatByteSize(recentBps)}/s)，切换备用线路"
                                                )
                                            }
                                        }
                                    }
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
                        if (!hasNextRoute && wasResumed && !retriedCleanSha) {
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
                    return@withContext finalFile
                } catch (t: Throwable) {
                    if (t is CancellationException) throw t
                    lastError = t
                    if (t is SlowRouteException) {
                        break
                    }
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
