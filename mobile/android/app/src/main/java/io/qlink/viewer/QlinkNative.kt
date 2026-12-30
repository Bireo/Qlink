package io.qlink.viewer

import android.util.Log

interface QlinkListener {
    fun onState(stateCode: Int, route: String, detail: String)
    fun onVideoFrame(codec: Int, keyframe: Boolean, frameId: Int, rtpTs90k: Int, data: ByteArray)
    fun onAudioPcm(sampleRate: Int, channels: Int, pcm: ShortArray)
    fun onTelemetry(rttMs: Float, fps: Float, kbps: Float, fecRecovered: Int, routeCode: Int)
    fun onEventJson(eventJson: String) {}
}

class QlinkNative(identityPath: String?) {
    companion object {
        private const val TAG = "QlinkNative"
        @Volatile
        var nativeLoaded: Boolean = false
            private set
        @Volatile
        var loadError: String? = null
            private set

        init {
            try {
                // Rust `qlink-mobile-ffi` is statically linked inside `libqlink_jni.so` —
                // single self-contained shared library with zero external DT_NEEDED paths!
                System.loadLibrary("qlink_jni")
                nativeLoaded = true
            } catch (t: Throwable) {
                nativeLoaded = false
                loadError = t.message ?: t.javaClass.simpleName
                Log.e(TAG, "Failed to load libqlink_jni.so", t)
            }
        }

        const val STATE_CONNECTING = 0
        const val STATE_CONNECTED = 1
        const val STATE_DISCONNECTED = 2
        const val STATE_ERROR = 3

        const val HOST_ACTION_QUALITY = 0
        const val HOST_ACTION_LOCK = 1
        const val HOST_ACTION_PRIVACY_SCREEN = 2
        const val HOST_ACTION_MUTE_HOST = 3
        const val HOST_ACTION_SEND_WOL = 4
        const val HOST_ACTION_REBOOT = 5
        const val HOST_ACTION_SHUTDOWN = 6
        const val HOST_ACTION_TURN_OFF_MONITOR = 7
        const val HOST_ACTION_OPEN_TASK_MANAGER = 8
        const val HOST_ACTION_RESTORE_MUTE_EXIT = 9
        const val HOST_ACTION_LOCK_ON_EXIT = 10
        const val HOST_ACTION_SWITCH_DISPLAY = 11
        const val HOST_ACTION_SET_RESOLUTION = 12
        const val HOST_ACTION_LAUNCH_APP = 13
        const val HOST_ACTION_SET_CURSOR_VISIBLE = 14
        const val HOST_ACTION_RELEASE_ALL_INPUT = 15
        const val HOST_ACTION_CREATE_VIRTUAL_DISPLAY = 16
        const val HOST_ACTION_DESTROY_VIRTUAL_DISPLAY = 17
        const val HOST_ACTION_CONFIGURE_VIRTUAL_DISPLAY = 18
        const val HOST_ACTION_UNLOCK_SESSION = 19
        const val HOST_ACTION_UPDATE_HOST = 20

        fun initDevLog(logDir: String, platform: String = "android", isDev: Boolean = BuildConfig.IS_DEV_CHANNEL): Int =
            if (nativeLoaded) runCatching { nativeInitDevLog(0L, logDir, platform, isDev) }.getOrDefault(-1) else -1

        fun logEvent(
            level: String,
            phase: String,
            domain: String,
            action: String,
            outcome: String,
            durationMs: Long = 0L,
            traceId: String = "",
            dataJson: String = "",
        ): Long = if (nativeLoaded) {
            runCatching { nativeLogEvent(0L, level, phase, domain, action, outcome, durationMs, traceId, dataJson) }.getOrDefault(0L)
        } else 0L

        fun markAnomaly(note: String = ""): Long =
            if (nativeLoaded) runCatching { nativeMarkAnomaly(0L, note) }.getOrDefault(0L) else 0L

        fun pollDiagEvents(sinceSeq: Long): String =
            if (nativeLoaded) runCatching { nativePollDiagEvents(0L, sinceSeq) }.getOrDefault("{}") else "{}"

        fun clearDiagEvents() {
            if (nativeLoaded) runCatching { nativeClearDiagEvents(0L) }
        }

        fun exportDiagnosticsZip(outPath: String, sliceOnly: Boolean): Int =
            if (nativeLoaded) runCatching { nativeExportDiagnostics(0L, outPath, sliceOnly) }.getOrDefault(-1) else -1

        @JvmStatic private external fun nativeInitDevLog(handle: Long, logDir: String, platform: String, isDev: Boolean): Int
        @JvmStatic private external fun nativeLogEvent(
            handle: Long,
            level: String,
            phase: String,
            domain: String,
            action: String,
            outcome: String,
            durationMs: Long,
            traceId: String,
            dataJson: String,
        ): Long
        @JvmStatic private external fun nativeMarkAnomaly(handle: Long, note: String): Long
        @JvmStatic private external fun nativePollDiagEvents(handle: Long, sinceSeq: Long): String
        @JvmStatic private external fun nativeClearDiagEvents(handle: Long)
        @JvmStatic private external fun nativeExportDiagnostics(handle: Long, outPath: String, sliceOnly: Boolean): Int
    }

    private val nativeLock = Any()
    @Volatile
    private var handle: Long = if (nativeLoaded) {
        runCatching { nativeCreate(identityPath) }.getOrDefault(0L)
    } else 0L
    private var cbCtx: Long = 0L
    private var eventCtx: Long = 0L

    fun isReady(): Boolean = nativeLoaded && handle != 0L

    fun setEventListener(listener: QlinkListener) {
        synchronized(nativeLock) {
            if (!isReady()) return
            val oldEvt = eventCtx
            eventCtx = 0L
            if (oldEvt != 0L) {
                runCatching { nativeClearEventListener(handle, oldEvt) }
            }
            eventCtx = runCatching { nativeSetEventListener(handle, listener) }.getOrDefault(0L)
        }
    }

    fun deviceId(): String = if (isReady()) runCatching { nativeDeviceId(handle) }.getOrDefault("") else ""

    data class BindPopProof(
        val publicKeyHex: String,
        val bindTimestamp: Long,
        val bindSignatureHex: String,
    )

    fun signBindPop(accountId: String): BindPopProof? {
        if (!isReady() || accountId.isBlank()) return null
        val raw = runCatching { nativeSignBindPop(handle, accountId.trim()) }.getOrNull() ?: return null
        return runCatching {
            val obj = org.json.JSONObject(raw)
            val pk = obj.optString("public_key_hex", "")
            val ts = obj.optLong("bind_timestamp", 0L)
            val sig = obj.optString("bind_signature_hex", "")
            if (pk.isNotEmpty() && ts > 0L && sig.isNotEmpty()) BindPopProof(pk, ts, sig) else null
        }.getOrNull()
    }

    fun setAssistCode(code: String?) {
        if (isReady()) runCatching { nativeSetAssistCode(handle, code?.trim()?.takeIf { it.isNotEmpty() }) }
    }

    fun setAllowPureRelay(allow: Boolean) {
        if (isReady()) runCatching { nativeSetAllowPureRelay(handle, allow) }
    }

    fun setAllowCfRelay(allow: Boolean) {
        if (isReady()) runCatching { nativeSetAllowCfRelay(handle, allow) }
    }

    fun setCellularNetwork(isCellular: Boolean) {
        if (isReady()) runCatching { nativeSetCellularNetwork(handle, isCellular) }
    }

    fun setForceTakeover(enable: Boolean) {
        if (isReady()) runCatching { nativeSetForceTakeover(handle, enable) }
    }

    fun setSenderName(name: String) {
        val trimmed = name.trim()
        if (isReady() && trimmed.isNotEmpty()) runCatching { nativeSetSenderName(handle, trimmed) }
    }

    fun submitAssistCode(code: String): Int {
        if (!isReady()) return -1
        return runCatching { nativeSubmitAssistCode(handle, code.trim()) }.getOrDefault(-1)
    }

    fun connect(
        hubUrl: String,
        targetId: String,
        stunAddr: String?,
        forceRelay: Boolean,
        relayAssist: Boolean = false,
        allowPureRelay: Boolean = false,
        allowCfRelay: Boolean = false,
        listener: QlinkListener,
    ) {
        synchronized(nativeLock) {
            disconnectLocked()
            if (!isReady()) {
                listener.onState(STATE_ERROR, "", "底层通信引擎初始化失败: ${loadError ?: "unknown"}")
                return
            }
            setAllowPureRelay(allowPureRelay)
            setAllowCfRelay(allowCfRelay)
            DevTelemetry.log(
                level = "INFO",
                domain = "ffi.session",
                action = "connect",
                outcome = "ok",
                phase = "CONNECTING",
                data = mapOf("target" to targetId, "force_relay" to forceRelay, "relay_assist" to relayAssist),
            )
            cbCtx = nativeConnect(handle, hubUrl, targetId, stunAddr, forceRelay, relayAssist, listener)
        }
    }

    fun sendMouseAbs(x: Float, y: Float) { if (isReady()) nativeSendMouseAbs(handle, x, y) }
    fun sendMouseRel(dx: Int, dy: Int) { if (isReady()) nativeSendMouseRel(handle, dx, dy) }
    fun sendMouseButton(button: Int, pressed: Boolean) { if (isReady()) nativeSendMouseButton(handle, button, pressed) }
    fun sendMouseButtonAt(x: Float, y: Float, button: Int, pressed: Boolean) { if (isReady()) nativeSendMouseButtonAt(handle, x, y, button, pressed) }
    fun sendMouseWheel(dx: Int, dy: Int) { if (isReady()) nativeSendMouseWheel(handle, dx, dy) }
    fun sendTouchFrame(ids: IntArray, phases: ByteArray, xs: FloatArray, ys: FloatArray) {
        if (isReady() && ids.isNotEmpty()) nativeSendTouchFrame(handle, ids, phases, xs, ys)
    }
    fun setVideoPaused(paused: Boolean) { if (isReady()) nativeSetVideoPaused(handle, paused) }
    fun sendKey(vk: Int, scan: Int, pressed: Boolean) { if (isReady()) nativeSendKey(handle, vk, scan, pressed) }
    fun sendText(text: String): Int {
        if (!isReady() || text.isEmpty() || '\u0000' in text) return 0
        if (text.length > 128 * 1024) return -1
        return nativeSendText(handle, text.encodeToByteArray())
    }
    fun sendGamepad(
        slot: Int,
        buttons: Int,
        leftTrigger: Int,
        rightTrigger: Int,
        leftX: Int,
        leftY: Int,
        rightX: Int,
        rightY: Int,
    ) {
        if (isReady()) nativeSendGamepad(handle, slot, buttons, leftTrigger, rightTrigger, leftX, leftY, rightX, rightY)
    }
    fun sendClipboard(text: String) {
        if (isReady() && '\u0000' !in text) nativeSendClipboard(handle, text.encodeToByteArray())
    }
    fun sendMicPcm(pcm: ShortArray) { if (isReady()) nativeSendMicPcm(handle, pcm) }
    fun requestIdr() { if (isReady()) nativeRequestIdr(handle) }
    fun setVideoCaps(codecMask: Int, maxWidth: Int, maxHeight: Int, maxFps: Int) {
        if (isReady()) nativeSetVideoCaps(handle, codecMask, maxWidth, maxHeight, maxFps)
    }
    fun setQualityIntent(mode: Int, manualBitrateKbps: Int = 0, maxFps: Int = 60, manualScalePct: Int = 100, allow444: Boolean = false) {
        if (isReady()) nativeSetQualityIntent(handle, mode, manualBitrateKbps, maxFps, manualScalePct, allow444)
    }
    fun reportThermalState(level: Int) {
        if (isReady()) nativeReportThermalState(handle, level)
    }
    fun notifyNetworkChanged() {
        runCatching { nativeNotifyNetworkChanged() }
    }
    fun requestCodecFallback(fromCodec: Int, toCodec: Int, reason: String) {
        if (isReady()) nativeRequestCodecFallback(handle, fromCodec, toCodec, reason)
    }
    fun sendHostCommand(action: Int, enabled: Boolean, arg: String = "") {
        DevTelemetry.log("INFO", "ffi.host_cmd", "cmd_$action", "ok", phase = "CONNECTED", data = mapOf("enabled" to enabled, "arg_len" to arg.length))
        if (isReady()) nativeSendHostCommand(handle, action, enabled, arg)
    }
    fun sendAnnotationStroke(strokeId: Long, colorArgb: Int, thickness: Float, pointsXy: FloatArray) {
        if (isReady() && pointsXy.size >= 2) {
            nativeSendAnnotationStroke(handle, strokeId, colorArgb, thickness, pointsXy)
        }
    }
    fun clearAnnotations() {
        if (isReady()) nativeClearAnnotations(handle)
    }

    fun fileList(hubUrl: String, targetId: String, remotePath: String, forceRelay: Boolean = false): String {
        if (!isReady()) return "{\"error\":\"底层通信引擎未就绪\"}"
        return listDirPage(hubUrl, targetId, remotePath, 0, 2000, "", forceRelay)
    }

    fun listDirPage(
        hubUrl: String,
        targetId: String,
        remotePath: String,
        cursor: Int = 0,
        limit: Int = 500,
        query: String = "",
        forceRelay: Boolean = false,
    ): String {
        if (!isReady()) return "{\"error\":\"底层通信引擎未就绪\",\"error_kind\":\"io_error\"}"
        return runCatching {
            nativeListDirPage(handle, hubUrl, targetId, remotePath, cursor, limit, query, forceRelay)
        }.getOrElse {
            "{\"error\":\"${it.message ?: "列表读取失败"}\",\"error_kind\":\"io_error\"}"
        }
    }

    fun enableFileHost(hubUrl: String, fileRoot: String, stunAddr: String? = null): Boolean {
        if (!isReady()) return false
        return runCatching { nativeEnableFileHost(handle, hubUrl, fileRoot, stunAddr) == 0 }
            .getOrDefault(false)
    }

    fun disableFileHost() {
        if (isReady()) runCatching { nativeDisableFileHost(handle) }
    }

    fun fileDownload(
        hubUrl: String,
        targetId: String,
        remotePath: String,
        localPath: String,
        forceRelay: Boolean = false,
    ): Result<Long> {
        if (!isReady()) return Result.failure(IllegalStateException("底层通信引擎未就绪"))
        val res = runCatching { nativeFileDownload(handle, hubUrl, targetId, remotePath, localPath, forceRelay) }
            .getOrElse { return Result.failure(it) }
        return when {
            res.startsWith("OK:") -> Result.success(res.removePrefix("OK:").toLongOrNull() ?: 0L)
            res == "PAUSED" -> Result.success(-2L)
            else -> Result.failure(IllegalStateException(res.removePrefix("ERR:")))
        }
    }

    fun fileUpload(
        hubUrl: String,
        targetId: String,
        localPath: String,
        remotePath: String,
        forceRelay: Boolean = false,
    ): Result<Long> {
        if (!isReady()) return Result.failure(IllegalStateException("底层通信引擎未就绪"))
        val res = runCatching { nativeFileUpload(handle, hubUrl, targetId, localPath, remotePath, forceRelay) }
            .getOrElse { return Result.failure(it) }
        return when {
            res.startsWith("OK:") -> Result.success(res.removePrefix("OK:").toLongOrNull() ?: 0L)
            res == "PAUSED" -> Result.success(-2L)
            else -> Result.failure(IllegalStateException(res.removePrefix("ERR:")))
        }
    }

    fun pauseFileTransfer() {
        if (isReady()) runCatching { nativeFilePause(handle) }
    }

    fun ptyOpen(
        hubUrl: String,
        targetId: String,
        sessionId: String = "mobile-main",
        cols: Int = 80,
        rows: Int = 24,
        forceRelay: Boolean = false,
    ): Int {
        if (!isReady()) return -1
        return runCatching { nativePtyOpen(handle, hubUrl, targetId, sessionId, cols, rows, forceRelay) }
            .getOrDefault(-1)
    }

    fun ptyWrite(data: String): Int = if (isReady()) runCatching { nativePtyWrite(handle, data) }.getOrDefault(-1) else -1
    fun ptyResize(cols: Int, rows: Int): Int = if (isReady()) runCatching { nativePtyResize(handle, cols, rows) }.getOrDefault(-1) else -1
    fun ptyClose() { if (isReady()) runCatching { nativePtyClose(handle) } }

    fun portForwardStart(
        hubUrl: String,
        targetId: String,
        localPort: Int,
        remoteHost: String,
        remotePort: Int,
        forceRelay: Boolean = false,
    ): Result<Pair<Int, String>> {
        if (!isReady()) return Result.failure(IllegalStateException("底层通信引擎未就绪"))
        val res = runCatching {
            nativePortForwardStart(handle, hubUrl, targetId, localPort, remoteHost, remotePort, forceRelay)
        }.getOrElse { return Result.failure(it) }
        return if (res.startsWith("OK:")) {
            val rest = res.removePrefix("OK:")
            val sep = rest.indexOf(':')
            if (sep > 0) {
                val p = rest.substring(0, sep).toIntOrNull() ?: localPort
                Result.success(p to rest.substring(sep + 1))
            } else {
                Result.success(localPort to rest)
            }
        } else {
            Result.failure(IllegalStateException(res.removePrefix("ERR:")))
        }
    }

    fun portForwardStop(localPort: Int): Boolean {
        if (!isReady()) return false
        return runCatching { nativePortForwardStop(handle, localPort) == 0 }.getOrDefault(false)
    }

    fun startAutoTest(): Int {
        if (!isReady()) return -1
        return runCatching { nativeStartAutoTest(handle) }.getOrDefault(-1)
    }

    fun stopAutoTest() {
        if (isReady()) runCatching { nativeStopAutoTest(handle) }
    }

    fun autoTestStatusJson(): String {
        if (!isReady()) return "{}"
        return runCatching { nativeAutoTestStatus(handle) }.getOrDefault("{}")
    }

    fun recordOutput(event: Int, ageNs: Long) {
        if (isReady()) nativeRecordOutput(handle, event, ageNs)
    }
    fun recordDecodePresent(decMs: Float, presentMs: Float) {
        if (isReady()) runCatching { nativeRecordDecodePresent(handle, decMs, presentMs) }
    }

    private fun disconnectLocked() {
        val oldCtx = cbCtx
        if (isReady() && oldCtx != 0L) {
            cbCtx = 0L
            DevTelemetry.log("INFO", "ffi.session", "disconnect", "ok", phase = "DISCONNECTING")
            runCatching { nativeDisconnect(handle, oldCtx) }
        }
    }

    fun disconnect() {
        synchronized(nativeLock) {
            disconnectLocked()
        }
    }

    fun destroy() {
        synchronized(nativeLock) {
            disconnectLocked()
            val oldEvt = eventCtx
            eventCtx = 0L
            if (isReady() && oldEvt != 0L) {
                runCatching { nativeClearEventListener(handle, oldEvt) }
            }
            val oldHandle = handle
            if (nativeLoaded && oldHandle != 0L) {
                handle = 0L
                runCatching { nativeDestroy(oldHandle) }
            }
        }
    }

    private external fun nativeCreate(idPath: String?): Long
    private external fun nativeSetEventListener(handle: Long, listener: QlinkListener): Long
    private external fun nativeClearEventListener(handle: Long, evtCtx: Long)
    private external fun nativeDeviceId(handle: Long): String
    private external fun nativeSetAssistCode(handle: Long, code: String?)
    private external fun nativeSetAllowPureRelay(handle: Long, allow: Boolean)
    private external fun nativeSetAllowCfRelay(handle: Long, allow: Boolean)
    private external fun nativeSetCellularNetwork(handle: Long, isCellular: Boolean)
    private external fun nativeSetForceTakeover(handle: Long, enable: Boolean)
    private external fun nativeSetSenderName(handle: Long, name: String)
    private external fun nativeSubmitAssistCode(handle: Long, code: String): Int
    private external fun nativeConnect(handle: Long, hubUrl: String, targetId: String, stunAddr: String?, forceRelay: Boolean, relayAssist: Boolean, listener: QlinkListener): Long
    private external fun nativeSendMouseAbs(handle: Long, x: Float, y: Float)
    private external fun nativeSendMouseRel(handle: Long, dx: Int, dy: Int)
    private external fun nativeSendMouseButton(handle: Long, button: Int, pressed: Boolean)
    private external fun nativeSendMouseButtonAt(handle: Long, x: Float, y: Float, button: Int, pressed: Boolean)
    private external fun nativeSendMouseWheel(handle: Long, dx: Int, dy: Int)
    private external fun nativeSendTouchFrame(handle: Long, ids: IntArray, phases: ByteArray, xs: FloatArray, ys: FloatArray)
    private external fun nativeSetVideoPaused(handle: Long, paused: Boolean)
    private external fun nativeSendKey(handle: Long, vk: Int, scan: Int, pressed: Boolean)
    private external fun nativeSendText(handle: Long, text: ByteArray): Int
    private external fun nativeSendGamepad(handle: Long, slot: Int, buttons: Int, lt: Int, rt: Int, lx: Int, ly: Int, rx: Int, ry: Int)
    private external fun nativeSendClipboard(handle: Long, text: ByteArray)
    private external fun nativeSendMicPcm(handle: Long, pcm: ShortArray)
    private external fun nativeRequestIdr(handle: Long)
    private external fun nativeSetVideoCaps(handle: Long, codecMask: Int, maxWidth: Int, maxHeight: Int, maxFps: Int)
    private external fun nativeSetQualityIntent(handle: Long, mode: Int, manualBitrateKbps: Int, maxFps: Int, manualScalePct: Int, allow444: Boolean)
    private external fun nativeReportThermalState(handle: Long, level: Int)
    private external fun nativeNotifyNetworkChanged()
    private external fun nativeRequestCodecFallback(handle: Long, fromCodec: Int, toCodec: Int, reason: String)
    private external fun nativeSendHostCommand(handle: Long, action: Int, enabled: Boolean, arg: String)
    private external fun nativeSendAnnotationStroke(handle: Long, strokeId: Long, colorArgb: Int, thickness: Float, pointsXy: FloatArray)
    private external fun nativeClearAnnotations(handle: Long)
    private external fun nativeFileList(handle: Long, hubUrl: String, targetId: String, remotePath: String, forceRelay: Boolean): String
    private external fun nativeListDirPage(
        handle: Long,
        hubUrl: String,
        targetId: String,
        remotePath: String,
        cursor: Int,
        limit: Int,
        query: String,
        forceRelay: Boolean,
    ): String
    private external fun nativeEnableFileHost(handle: Long, hubUrl: String, fileRoot: String, stunAddr: String?): Int
    private external fun nativeDisableFileHost(handle: Long)
    private external fun nativeFileDownload(handle: Long, hubUrl: String, targetId: String, remotePath: String, localPath: String, forceRelay: Boolean): String
    private external fun nativeFileUpload(handle: Long, hubUrl: String, targetId: String, localPath: String, remotePath: String, forceRelay: Boolean): String
    private external fun nativeFilePause(handle: Long)
    private external fun nativePtyOpen(handle: Long, hubUrl: String, targetId: String, sessionId: String, cols: Int, rows: Int, forceRelay: Boolean): Int
    private external fun nativePtyWrite(handle: Long, data: String): Int
    private external fun nativePtyResize(handle: Long, cols: Int, rows: Int): Int
    private external fun nativePtyClose(handle: Long)
    private external fun nativePortForwardStart(handle: Long, hubUrl: String, targetId: String, localPort: Int, remoteHost: String, remotePort: Int, forceRelay: Boolean): String
    private external fun nativePortForwardStop(handle: Long, localPort: Int): Int
    private external fun nativeDisconnect(handle: Long, ctx: Long)
    private external fun nativeDestroy(handle: Long)
    private external fun nativeStartAutoTest(handle: Long): Int
    private external fun nativeStopAutoTest(handle: Long)
    private external fun nativeAutoTestStatus(handle: Long): String
    private external fun nativeRecordOutput(handle: Long, event: Int, ageNs: Long)
    private external fun nativeRecordDecodePresent(handle: Long, decMs: Float, presentMs: Float)
    private external fun nativeSignBindPop(handle: Long, accountId: String): String?
}
