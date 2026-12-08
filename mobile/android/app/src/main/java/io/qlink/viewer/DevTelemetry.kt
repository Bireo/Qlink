package io.qlink.viewer

import android.content.Context
import android.content.Intent
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import android.os.Build
import androidx.core.content.FileProvider
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import org.json.JSONObject
import java.io.BufferedReader
import java.io.File
import java.io.InputStreamReader
import java.net.HttpURLConnection
import java.net.URL
import java.util.concurrent.atomic.AtomicBoolean

object DevTelemetry {
    val isDevChannel: Boolean get() = BuildConfig.IS_DEV_CHANNEL
    private val initialized = AtomicBoolean(false)

    fun init(context: Context) {
        if (!initialized.compareAndSet(false, true)) return
        val appCtx = context.applicationContext
        val logDir = File(appCtx.filesDir, "dev-logs")
        runCatching { logDir.mkdirs() }
        QlinkNative.initDevLog(logDir.absolutePath, "android", isDevChannel)
        log(
            level = "INFO",
            domain = "app.lifecycle",
            action = "boot",
            outcome = "ok",
            data = mapOf(
                "channel" to if (isDevChannel) "dev" else "prod",
                "version" to AppUpdater.currentAppVersion(appCtx),
                "device" to "${Build.MANUFACTURER} ${Build.MODEL}",
                "sdk" to Build.VERSION.SDK_INT,
            ),
        )
        if (!isDevChannel) return

        // Global uncaught crash interceptor (flushes synchronously to JSONL before crash propagates)
        val prevHandler = Thread.getDefaultUncaughtExceptionHandler()
        Thread.setDefaultUncaughtExceptionHandler { thread, throwable ->
            runCatching {
                log(
                    level = "ERROR",
                    domain = "app.crash",
                    action = "uncaught_exception",
                    outcome = "err",
                    data = mapOf(
                        "thread" to thread.name,
                        "type" to throwable.javaClass.name,
                        "msg" to (throwable.message ?: "").take(400),
                        "top" to (throwable.stackTrace.firstOrNull()?.toString() ?: ""),
                    ),
                )
            }
            prevHandler?.uncaughtException(thread, throwable)
        }

        // Network switch observer (Wi-Fi <-> 5G / VPN / lost)
        runCatching {
            val cm = appCtx.getSystemService(Context.CONNECTIVITY_SERVICE) as? ConnectivityManager ?: return@runCatching
            cm.registerDefaultNetworkCallback(object : ConnectivityManager.NetworkCallback() {
                override fun onAvailable(network: Network) {
                    val caps = cm.getNetworkCapabilities(network)
                    val kind = when {
                        caps?.hasTransport(NetworkCapabilities.TRANSPORT_VPN) == true -> "vpn"
                        caps?.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) == true -> "wifi"
                        caps?.hasTransport(NetworkCapabilities.TRANSPORT_CELLULAR) == true -> "cellular"
                        caps?.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET) == true -> "ethernet"
                        else -> "other"
                    }
                    log("INFO", "net.os", "network_available", "ok", data = mapOf("kind" to kind))
                }

                override fun onLost(network: Network) {
                    log("WARN", "net.os", "network_lost", "err")
                }
            })
        }
    }

    fun log(
        level: String,
        domain: String,
        action: String,
        outcome: String,
        durationMs: Long = 0L,
        phase: String = "IDLE",
        traceId: String = "",
        data: Map<String, Any?>? = null,
    ) {
        if (!isDevChannel && level != "ERROR") return
        val jsonStr = if (data.isNullOrEmpty()) "" else runCatching {
            val obj = JSONObject()
            for ((k, v) in data) {
                if (v != null) obj.put(k, v)
            }
            obj.toString().take(3500)
        }.getOrDefault("")
        QlinkNative.logEvent(level, phase, domain, action, outcome, durationMs, traceId, jsonStr)
    }

    fun logUi(action: String, detail: String = "") {
        if (!isDevChannel) return
        log("INFO", "ui.action", action, "ok", data = if (detail.isNotEmpty()) mapOf("detail" to detail) else null)
    }

    fun logApi(method: String, path: String, status: Int, durationMs: Long, error: String? = null) {
        if (!isDevChannel && error == null) return
        val pathOnly = path.substringBefore('?')
        val level = when {
            error != null && (status >= 500 || status <= 0) -> "ERROR"
            error != null -> "WARN"
            else -> "INFO"
        }
        val map = mutableMapOf<String, Any?>("status" to status)
        if (!error.isNullOrBlank()) map["error"] = error.take(300)
        log(level, "http.api", "$method $pathOnly", if (error == null) "ok" else "err", durationMs, data = map)
    }

    fun markAnomaly(note: String = ""): Long = QlinkNative.markAnomaly(note)
    fun poll(sinceSeq: Long): String = QlinkNative.pollDiagEvents(sinceSeq)
    fun clear() = QlinkNative.clearDiagEvents()
    fun setStage7Capture(enabled: Boolean, rawIp: Boolean = false): Int = QlinkNative.setStage7Capture(enabled, rawIp)
    fun clearStage7Capture(): Int = QlinkNative.clearStage7Capture()
    fun getStage7StatusJson(): String = QlinkNative.getStage7StatusJson()

    suspend fun exportZipFile(context: Context, sliceOnly: Boolean): Result<File> = withContext(Dispatchers.IO) {
        runCatching {
            val dir = File(context.cacheDir, "diag").apply { mkdirs() }
            val tag = if (sliceOnly) "slice" else "full"
            val ch = if (isDevChannel) "dev" else "prod"
            val outFile = File(dir, "qlink-$ch-$tag-${System.currentTimeMillis() / 1000}.qlink-diag.zip")
            val bytes = QlinkNative.exportDiagnosticsZip(outFile.absolutePath, sliceOnly)
            if (bytes <= 0 || !outFile.exists()) {
                throw IllegalStateException("导出诊断压缩包失败 (rc=$bytes)")
            }
            outFile
        }
    }

    suspend fun shareZipFile(context: Context, sliceOnly: Boolean): Result<File> {
        val fileRes = exportZipFile(context, sliceOnly)
        fileRes.onSuccess { file ->
            withContext(Dispatchers.Main) {
                val uri = FileProvider.getUriForFile(context, "${context.packageName}.fileprovider", file)
                val share = Intent(Intent.ACTION_SEND).apply {
                    type = "application/zip"
                    putExtra(Intent.EXTRA_STREAM, uri)
                    putExtra(Intent.EXTRA_SUBJECT, file.name)
                    addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
                    addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                }
                context.startActivity(Intent.createChooser(share, "分享 Qlink 诊断压缩包").addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
            }
        }
        return fileRes
    }

    suspend fun uploadZipToHub(
        context: Context,
        hubHttp: String,
        token: String,
        deviceId: String,
        sessionId: String,
        sliceOnly: Boolean,
    ): Result<String> = withContext(Dispatchers.IO) {
        runCatching {
            if (token.isBlank()) throw IllegalStateException("请先登录账号后再上传诊断包")
            val zipFile = exportZipFile(context, sliceOnly).getOrThrow()
            try {
                val base = HubAccountClient.normalizeHttp(hubHttp)
                val conn = (URL("$base/api/dev/diag-upload").openConnection() as HttpURLConnection).apply {
                    requestMethod = "POST"
                    connectTimeout = 15_000
                    readTimeout = 30_000
                    doOutput = true
                    setRequestProperty("Authorization", "Bearer $token")
                    setRequestProperty("Content-Type", "application/zip")
                    setRequestProperty("X-Qlink-Platform", "android")
                    setRequestProperty("X-Qlink-Device-Id", deviceId.ifBlank { "nodev" })
                    setRequestProperty("X-Qlink-Session-Id", sessionId.ifBlank { "idle" })
                    setRequestProperty("X-Qlink-Slice", if (sliceOnly) "1" else "0")
                }
                try {
                    zipFile.inputStream().use { input ->
                        conn.outputStream.use { output -> input.copyTo(output) }
                    }
                    val code = conn.responseCode
                    val stream = if (code in 200..299) conn.inputStream else conn.errorStream
                    val body = stream?.let { BufferedReader(InputStreamReader(it, Charsets.UTF_8)).readText() }.orEmpty()
                    val obj = runCatching { JSONObject(body) }.getOrNull()
                    if (code !in 200..299) {
                        throw IllegalStateException(obj?.optString("error")?.takeIf { it.isNotBlank() } ?: "上传失败 (HTTP $code)")
                    }
                    val id = obj?.optString("id").orEmpty().ifBlank { "ok" }
                    val kb = (zipFile.length() / 1024.0)
                    "已上传 ${String.format("%.1f", kb)} KB · ID: $id"
                } finally {
                    conn.disconnect()
                }
            } finally {
                runCatching { zipFile.delete() }
            }
        }
    }
}
