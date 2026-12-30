package io.qlink.viewer

import android.Manifest
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.os.Environment
import android.provider.Settings
import androidx.core.content.ContextCompat
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import org.json.JSONArray
import org.json.JSONObject
import java.io.BufferedReader
import java.io.File
import java.io.IOException
import java.io.InputStreamReader
import java.io.OutputStreamWriter
import java.net.HttpURLConnection
import java.net.SocketTimeoutException
import java.net.URL
import java.net.URLEncoder
import java.util.concurrent.atomic.AtomicReference

data class MobileRemoteFileEntry(
    val name: String,
    val isDir: Boolean,
    val size: Long,
    val modifiedUnixS: Long,
)

data class MobileRemoteListResult(
    val path: String,
    val entries: List<MobileRemoteFileEntry>,
    val permissionNeeded: Boolean = false,
)

/**
 * Authenticated Hub Mobile File Bridge agent + caller client.
 *
 * Uses Android's built-in HttpURLConnection (matching HubAccountClient / AppUpdater)
 * with 35s read timeout on long-poll and fixed-length streaming on file transfers.
 */
object MobileFileAgent {
    private const val POLL_CONNECT_TIMEOUT_MS = 10_000
    private const val POLL_READ_TIMEOUT_MS = 35_000
    private const val RPC_CONNECT_TIMEOUT_MS = 10_000
    private const val RPC_READ_TIMEOUT_MS = 25_000
    private const val TRANSFER_CONNECT_TIMEOUT_MS = 15_000
    private const val TRANSFER_READ_TIMEOUT_MS = 120_000
    private const val IO_BUF_SIZE = 64 * 1024

    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private val activePollConn = AtomicReference<HttpURLConnection?>(null)

    @Volatile
    private var runningKey: String = ""
    private var agentJob: Job? = null

    fun isMobileDevice(osName: String): Boolean {
        val s = osName.trim().lowercase()
        return s.contains("android") ||
            s.contains("ios") ||
            s.contains("iphone") ||
            s.contains("ipad") ||
            s.contains("harmony")
    }

    fun hasAllFilesAccess(context: Context): Boolean {
        return if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            Environment.isExternalStorageManager()
        } else {
            ContextCompat.checkSelfPermission(
                context,
                Manifest.permission.READ_EXTERNAL_STORAGE,
            ) == PackageManager.PERMISSION_GRANTED &&
                ContextCompat.checkSelfPermission(
                    context,
                    Manifest.permission.WRITE_EXTERNAL_STORAGE,
                ) == PackageManager.PERMISSION_GRANTED
        }
    }

    /**
     * Resolves the accessible root directory and whether full storage permission is still needed.
     */
    fun resolveRootDir(context: Context): Pair<File, Boolean> {
        val granted = hasAllFilesAccess(context)
        if (granted) {
            val ext = Environment.getExternalStorageDirectory()
            if (ext != null && ext.exists() && ext.isDirectory && ext.canRead()) {
                return ext to false
            }
        }
        val fallback = File(context.getExternalFilesDir(null) ?: context.filesDir, "QlinkDownloads")
            .apply { mkdirs() }
        return fallback to !granted
    }

    @Volatile
    private var activeNativeClient: QlinkNative? = null

    @Synchronized
    fun start(
        hubHttp: String,
        token: String,
        deviceId: String,
        context: Context,
        nativeClient: QlinkNative? = null,
    ) {
        val base = HubAccountClient.normalizeHttp(hubHttp)
        if (token.isBlank() || !deviceId.startsWith("QL-")) {
            stop()
            return
        }
        val appCtx = context.applicationContext
        val (root, _) = resolveRootDir(appCtx)
        val key = "$base|$token|$deviceId|${root.absolutePath}"
        if (runningKey == key && agentJob?.isActive == true) return
        stop()
        runningKey = key
        activeNativeClient = nativeClient
        if (nativeClient != null) {
            nativeClient.enableFileHost(HubAccountClient.httpToWs(base), root.absolutePath, null)
        }
        agentJob = scope.launch {
            pollLoop(base, token, deviceId, appCtx)
        }
    }

    @Synchronized
    fun stop() {
        runningKey = ""
        activeNativeClient?.disableFileHost()
        activeNativeClient = null
        agentJob?.cancel()
        agentJob = null
        activePollConn.getAndSet(null)?.let { conn ->
            runCatching { conn.disconnect() }
        }
    }

    private suspend fun pollLoop(
        base: String,
        token: String,
        deviceId: String,
        context: Context,
    ) {
        var backoffMs = 1_000L
        val pollUrl = "$base/api/mobile-files/poll?device_id=${urlEnc(deviceId)}"
        while (currentCoroutineContext().isActive) {
            var conn: HttpURLConnection? = null
            try {
                conn = (URL(pollUrl).openConnection() as HttpURLConnection).apply {
                    requestMethod = "GET"
                    connectTimeout = POLL_CONNECT_TIMEOUT_MS
                    readTimeout = POLL_READ_TIMEOUT_MS
                    setRequestProperty("Accept", "application/json")
                    setRequestProperty("Authorization", "Bearer $token")
                }
                activePollConn.set(conn)
                val code = conn.responseCode
                val bodyText = readResponseText(conn, code)
                if (code == 200) {
                    backoffMs = 1_000L
                    val obj = runCatching { JSONObject(bodyText) }.getOrNull()
                    val cmd = obj?.takeIf { !it.isNull("cmd") }?.optJSONObject("cmd")
                    if (cmd != null) {
                        scope.launch {
                            handleCommand(base, token, context, cmd)
                        }
                    }
                } else if (code == 401 || code == 403 || code == 404) {
                    delay(10_000L)
                } else {
                    delay(backoffMs)
                    backoffMs = (backoffMs * 2).coerceAtMost(15_000L)
                }
            } catch (e: CancellationException) {
                throw e
            } catch (_: SocketTimeoutException) {
                delay(200L)
            } catch (_: Throwable) {
                if (!currentCoroutineContext().isActive) break
                delay(backoffMs)
                backoffMs = (backoffMs * 2).coerceAtMost(15_000L)
            } finally {
                activePollConn.compareAndSet(conn, null)
                runCatching { conn?.disconnect() }
            }
        }
    }

    private fun handleCommand(
        base: String,
        token: String,
        context: Context,
        cmd: JSONObject,
    ) {
        val reqId = cmd.optString("req_id", "")
        val op = cmd.optString("op", "")
        val path = cmd.optString("path", "")
        val dir = cmd.optString("dir", "")
        val name = cmd.optString("name", "")
        val transferId = cmd.optString("transfer_id", "")

        when (op) {
            "list" -> {
                try {
                    val (root, permNeeded) = resolveRootDir(context)
                    val target = resolveConfined(root, path)
                    if (!target.exists() || !target.isDirectory) {
                        postReply(base, token, reqId = reqId, error = "目录不存在")
                        return
                    }
                    val children = target.listFiles()?.sortedWith(
                        compareByDescending<File> { it.isDirectory }.thenBy { it.name.lowercase() }
                    ) ?: emptyList()
                    val arr = JSONArray()
                    for (f in children) {
                        arr.put(
                            JSONObject()
                                .put("name", f.name)
                                .put("is_dir", f.isDirectory)
                                .put("size", if (f.isDirectory) 0L else f.length())
                                .put("modified_unix_s", f.lastModified() / 1000L)
                        )
                    }
                    val payload = JSONObject()
                        .put("path", toRelativePath(root.canonicalFile, target.canonicalFile))
                        .put("entries", arr)
                        .put("permission_needed", permNeeded)
                    postReply(base, token, reqId = reqId, payload = payload)
                } catch (e: Throwable) {
                    postReply(base, token, reqId = reqId, error = e.message ?: "读取目录失败")
                }
            }

            "mkdir" -> {
                try {
                    val (root, _) = resolveRootDir(context)
                    val target = resolveConfined(root, path)
                    if (target.canonicalFile == root.canonicalFile) {
                        postReply(base, token, reqId = reqId, error = "无效目录路径")
                        return
                    }
                    if (!target.exists() && !target.mkdirs()) {
                        postReply(base, token, reqId = reqId, error = "创建目录失败")
                        return
                    }
                    val payload = JSONObject()
                        .put("ok", true)
                        .put("path", toRelativePath(root.canonicalFile, target.canonicalFile))
                    postReply(base, token, reqId = reqId, payload = payload)
                } catch (e: Throwable) {
                    postReply(base, token, reqId = reqId, error = e.message ?: "创建目录失败")
                }
            }

            "delete" -> {
                try {
                    val (root, _) = resolveRootDir(context)
                    val target = resolveConfined(root, path)
                    if (target.canonicalFile == root.canonicalFile) {
                        postReply(base, token, reqId = reqId, error = "不能删除根目录")
                        return
                    }
                    if (!target.exists()) {
                        postReply(base, token, reqId = reqId, error = "文件不存在")
                        return
                    }
                    val deleted = if (target.isDirectory) target.deleteRecursively() else target.delete()
                    if (!deleted) {
                        postReply(base, token, reqId = reqId, error = "删除失败，请检查权限")
                        return
                    }
                    postReply(base, token, reqId = reqId, payload = JSONObject().put("ok", true))
                } catch (e: Throwable) {
                    postReply(base, token, reqId = reqId, error = e.message ?: "删除失败")
                }
            }

            "push_file", "pull_file" -> {
                if (transferId.isBlank()) return
                postReply(
                    base,
                    token,
                    transferId = transferId,
                    error = "手机互传已升级为纯 P2P QUIC 直连，不再经过阿里云服务器转发",
                )
            }

            else -> {
                if (reqId.isNotBlank()) {
                    postReply(base, token, reqId = reqId, error = "不支持的操作: $op")
                }
            }
        }
    }

    private fun postReply(
        base: String,
        token: String,
        reqId: String? = null,
        transferId: String? = null,
        payload: JSONObject? = null,
        error: String? = null,
        bytes: Long? = null,
    ) {
        val body = JSONObject()
        if (!reqId.isNullOrBlank()) body.put("req_id", reqId)
        if (!transferId.isNullOrBlank()) body.put("transfer_id", transferId)
        if (payload != null) body.put("payload", payload)
        if (error != null) body.put("error", error)
        if (bytes != null) body.put("bytes", bytes)
        var conn: HttpURLConnection? = null
        try {
            conn = (URL("$base/api/mobile-files/reply").openConnection() as HttpURLConnection).apply {
                requestMethod = "POST"
                connectTimeout = RPC_CONNECT_TIMEOUT_MS
                readTimeout = RPC_READ_TIMEOUT_MS
                doOutput = true
                setRequestProperty("Authorization", "Bearer $token")
                setRequestProperty("Content-Type", "application/json; charset=utf-8")
            }
            OutputStreamWriter(conn.outputStream, Charsets.UTF_8).use { it.write(body.toString()) }
            val code = conn.responseCode
            readResponseText(conn, code)
        } catch (_: Throwable) {
            // Best-effort reply; hub will clean up on timeout if network dropped
        } finally {
            runCatching { conn?.disconnect() }
        }
    }

    /**
     * Strictly resolves [rawPath] inside [root], allowing shared storage root & standard user
     * folders (Download/Documents/Pictures/DCIM/etc.) while rejecting `..` traversal, symlink
     * escapes outside [root], and Android app-private/system subtrees (`Android/data`, `Android/obb`).
     */
    internal fun resolveConfined(root: File, rawPath: String): File {
        val rootCanon = root.canonicalFile
        val rootPath = rootCanon.path
        val normalized = rawPath.trim().replace('\\', '/')
        val stripped = when {
            normalized.isEmpty() || normalized == "/" || normalized == "." -> ""
            normalized == rootPath -> ""
            normalized.startsWith("$rootPath/") -> normalized.removePrefix("$rootPath/")
            normalized == "/sdcard" || normalized == "/sdcard/" -> ""
            normalized.startsWith("/sdcard/") -> normalized.removePrefix("/sdcard/")
            normalized == "/storage/emulated/0" || normalized == "/storage/emulated/0/" -> ""
            normalized.startsWith("/storage/emulated/0/") -> normalized.removePrefix("/storage/emulated/0/")
            else -> normalized.trimStart('/')
        }
        val segments = stripped.split('/').filter { it.isNotEmpty() && it != "." }
        for (seg in segments) {
            if (seg == "..") {
                throw SecurityException("禁止越权路径访问")
            }
        }
        // Block Android app-private/system directories even when MANAGE_EXTERNAL_STORAGE is granted
        if (segments.size >= 2 && segments[0].equals("Android", ignoreCase = true)) {
            val sub = segments[1].lowercase()
            if (sub == "data" || sub == "obb" || sub == "sandbox") {
                throw SecurityException("禁止越权路径访问")
            }
        }
        val candidate = if (segments.isEmpty()) {
            rootCanon
        } else {
            File(rootCanon, segments.joinToString(File.separator))
        }
        val candCanon = candidate.canonicalFile
        val prefix = if (rootPath.endsWith(File.separator)) rootPath else rootPath + File.separator
        if (candCanon.path != rootPath && !candCanon.path.startsWith(prefix)) {
            throw SecurityException("禁止越权路径访问")
        }
        // Only check intermediate ancestors strictly inside `rootCanon`; never step above `rootCanon`
        // (for root listings where `candidate == rootCanon`, `candidate.parentFile` is outside `root`!).
        if (segments.isNotEmpty()) {
            var anc: File? = candidate.parentFile
            while (anc != null && anc != rootCanon && !anc.exists()) {
                anc = anc.parentFile
            }
            if (anc != null && anc != rootCanon) {
                val ancCanon = anc.canonicalFile
                if (ancCanon.path != rootPath && !ancCanon.path.startsWith(prefix)) {
                    throw SecurityException("禁止越权路径访问")
                }
            }
        }
        return candCanon
    }

    private fun toRelativePath(rootCanon: File, targetCanon: File): String {
        val r = rootCanon.path.trimEnd(File.separatorChar)
        val t = targetCanon.path.trimEnd(File.separatorChar)
        if (t == r) return ""
        return t.removePrefix("$r${File.separator}").replace('\\', '/')
    }

    // -------------------------------------------------------------------------
    // Caller suspend helpers (Android browsing / transferring with another mobile device)
    // -------------------------------------------------------------------------

    suspend fun listRemoteMobileDir(
        hubHttp: String,
        token: String,
        targetDeviceId: String,
        path: String,
        currentOwner: () -> Boolean,
    ): MobileRemoteListResult = withContext(Dispatchers.IO) {
        val obj = postJsonRpc(
            hubHttp = hubHttp,
            token = token,
            currentOwner = currentOwner,
            endpoint = "/api/mobile-files/list",
            body = JSONObject()
                .put("target_device_id", targetDeviceId)
                .put("path", path),
        )
        val arr = obj.optJSONArray("entries")
        val list = mutableListOf<MobileRemoteFileEntry>()
        if (arr != null) {
            for (i in 0 until arr.length()) {
                val item = arr.getJSONObject(i)
                list.add(
                    MobileRemoteFileEntry(
                        name = item.optString("name"),
                        isDir = item.optBoolean("is_dir"),
                        size = item.optLong("size"),
                        modifiedUnixS = item.optLong("modified_unix_s"),
                    )
                )
            }
        }
        MobileRemoteListResult(
            path = obj.optString("path", path),
            entries = list,
            permissionNeeded = obj.optBoolean("permission_needed", false),
        )
    }

    suspend fun mkdirRemoteMobile(
        hubHttp: String,
        token: String,
        targetDeviceId: String,
        path: String,
        currentOwner: () -> Boolean,
    ) = withContext(Dispatchers.IO) {
        postJsonRpc(
            hubHttp = hubHttp,
            token = token,
            currentOwner = currentOwner,
            endpoint = "/api/mobile-files/mkdir",
            body = JSONObject()
                .put("target_device_id", targetDeviceId)
                .put("path", path),
        )
        Unit
    }

    suspend fun deleteRemoteMobileFile(
        hubHttp: String,
        token: String,
        targetDeviceId: String,
        path: String,
        currentOwner: () -> Boolean,
    ) = withContext(Dispatchers.IO) {
        postJsonRpc(
            hubHttp = hubHttp,
            token = token,
            currentOwner = currentOwner,
            endpoint = "/api/mobile-files/delete",
            body = JSONObject()
                .put("target_device_id", targetDeviceId)
                .put("path", path),
        )
        Unit
    }

    suspend fun downloadRemoteMobileFile(
        hubHttp: String,
        token: String,
        targetDeviceId: String,
        remotePath: String,
        destFile: File,
        onProgress: ((Long) -> Unit)? = null,
    ): Long {
        throw UnsupportedOperationException("手机互传已升级为纯 P2P QUIC 直连，不再经过阿里云服务器转发")
    }

    suspend fun uploadRemoteMobileFile(
        hubHttp: String,
        token: String,
        targetDeviceId: String,
        remoteDir: String,
        fileName: String,
        localFile: File,
        onProgress: ((Long) -> Unit)? = null,
    ): Long {
        throw UnsupportedOperationException("手机互传已升级为纯 P2P QUIC 直连，不再经过阿里云服务器转发")
    }

    private fun postJsonRpc(
        hubHttp: String,
        token: String,
        endpoint: String,
        body: JSONObject,
        currentOwner: () -> Boolean,
    ): JSONObject {
        val base = HubAccountClient.normalizeHttp(hubHttp)
        var conn: HttpURLConnection? = null
        try {
            conn = (URL("$base$endpoint").openConnection() as HttpURLConnection).apply {
                requestMethod = "POST"
                connectTimeout = RPC_CONNECT_TIMEOUT_MS
                readTimeout = RPC_READ_TIMEOUT_MS
                doOutput = true
                setRequestProperty("Accept", "application/json")
                setRequestProperty("Content-Type", "application/json; charset=utf-8")
                setRequestProperty("Authorization", "Bearer $token")
            }
            check(currentOwner()) { "工具会话已失效" }
            OutputStreamWriter(conn.outputStream, Charsets.UTF_8).use { it.write(body.toString()) }
            val code = conn.responseCode
            val text = readResponseText(conn, code)
            val json = runCatching { JSONObject(text) }.getOrDefault(JSONObject())
            if (code !in 200..299) {
                throw RuntimeException(json.optString("error", "请求失败 ($code)"))
            }
            if (json.has("error") && !json.isNull("error")) {
                val err = json.optString("error")
                if (err.isNotBlank()) throw RuntimeException(err)
            }
            return json
        } finally {
            runCatching { conn?.disconnect() }
        }
    }

    private fun readResponseText(conn: HttpURLConnection, code: Int): String {
        val stream = if (code in 200..299) conn.inputStream else conn.errorStream
        return stream?.let { s ->
            BufferedReader(InputStreamReader(s, Charsets.UTF_8)).use { it.readText() }
        } ?: ""
    }

    private fun extractError(body: String, fallback: String): String {
        val msg = runCatching { JSONObject(body).optString("error", "") }.getOrDefault("")
        return msg.ifBlank { fallback }
    }

    private fun urlEnc(raw: String): String =
        URLEncoder.encode(raw, "UTF-8").replace("+", "%20")
}
