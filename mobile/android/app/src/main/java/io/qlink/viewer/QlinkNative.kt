package io.qlink.viewer

import android.util.Log

interface QlinkListener {
    fun onState(stateCode: Int, route: String, detail: String)
    fun onVideoFrame(codec: Int, keyframe: Boolean, frameId: Int, rtpTs90k: Int, data: ByteArray)
    fun onAudioPcm(sampleRate: Int, channels: Int, pcm: ShortArray)
    fun onTelemetry(rttMs: Float, fps: Float, kbps: Float, fecRecovered: Int, routeCode: Int)
    fun onEventJson(eventJson: String) {}
}

/** Pin the original native object for the entire call, including blocking tool work.
 * Closing forbids admission immediately. Cancellation runs while the handle still exists;
 * only the reaper waits on outstanding readers. No UI wait and no forced free. */
internal class NativeHandleLifetime {
    private val readers = java.util.concurrent.locks.ReentrantReadWriteLock()
    private val closing = java.util.concurrent.atomic.AtomicBoolean(false)
    val isClosing: Boolean get() = closing.get()
    fun <T> use(get: () -> Long, call: (Long) -> T): T? {
        val lock = readers.readLock()
        if (closing.get() || !lock.tryLock()) return null
        return try {
            if (closing.get()) null else get().takeIf { it != 0L }?.let(call)
        } finally { lock.unlock() }
    }
    fun close(handle: Long, cancel: () -> Unit, enqueue: (() -> Unit) -> Unit, destroy: (Long) -> Unit) {
        if (!closing.compareAndSet(false, true)) return
        if (handle != 0L) enqueue {
            // The UI only seals admission. Even synchronous native callback
            // cancellation is done on this reaper, before draining readers.
            try { cancel() } finally {
                val write = readers.writeLock(); write.lock()
                try { destroy(handle) } finally { write.unlock() }
            }
        }
    }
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
        const val STATE_CONNECTING_PROGRESS = 4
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
    // Native callback threads may be inside Rust's live-callback guard. They never
    // wait for nativeLock or for shutdown, which drains those callbacks.
    private val feedbackLifetime = NativeHandleLifetime()
    private fun <T> withFeedbackHandle(action: (Long) -> T): T? =
        feedbackLifetime.use({ if (nativeLoaded) handle else 0L }, action)
    private fun <T : Any> withToolHandle(action: (Long) -> T): T =
        withFeedbackHandle(action) ?: throw IllegalStateException("工具会话已结束")
    internal fun captureDecoderTransport(generation: Long): DecoderTransport? = withFeedbackHandle { h ->
        val epoch = nativeConnectionEpoch(h)
        val attempt = if (epoch > 0L) nativeTransportAttempt(h, epoch) else 0L
        if (attempt > 0L) {
            // Opt into a first-surface receipt before Rust sends the first frame.
            nativeScopedOutput(h, 5, 0L, epoch, attempt)
            DecoderTransport(epoch, attempt, generation)
        } else null
    }
    internal fun stillCurrent(stamp: DecoderTransport) = withFeedbackHandle {
        nativeTransportAttempt(it, stamp.epoch) == stamp.attempt
    } == true
    internal fun retryStartupRelay(s: DecoderTransport): Boolean =
        withFeedbackHandle { nativeRetryStartupRelay(it, s.epoch, s.attempt) } == true
    internal fun decoderIdr(s: DecoderTransport) { withFeedbackHandle { nativeScopedIdr(it, s.epoch, s.attempt) } }
    internal fun decoderFallback(s: DecoderTransport, from: Int, to: Int, reason: String) {
        withFeedbackHandle { nativeScopedFallback(it, from, to, reason, s.epoch, s.attempt) }
    }
    internal fun decoderOutput(s: DecoderTransport, event: Int, age: Long) {
        withFeedbackHandle { nativeScopedOutput(it, event, age, s.epoch, s.attempt) }
    }
    internal fun decoderTiming(s: DecoderTransport, dec: Float, present: Float) {
        withFeedbackHandle { nativeScopedTiming(it, dec, present, s.epoch, s.attempt) }
    }
    @Volatile private var handle: Long = if (nativeLoaded) {
        runCatching { nativeCreate(identityPath) }.getOrDefault(0L)
    } else 0L
    private var cbCtx: Long = 0L
    // Read/written only inside nativeLock; never rely on reusable JNI pointer identity.
    private var connectionGeneration = 0L
    private var eventCtx: Long = 0L

    fun isReady(): Boolean = nativeLoaded && handle != 0L && !feedbackLifetime.isClosing

    // Never hold nativeLock inside a foreign event callback; UI invokes this after dispatch.
    fun connectionEpoch(): Long = withFeedbackHandle { nativeConnectionEpoch(it) } ?: 0L

    fun clearEventListener() {
        synchronized(nativeLock) {
            val old = eventCtx
            eventCtx = 0L
            if (isReady() && old != 0L) nativeClearEventListener(handle, old)
        }
    }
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

    fun deviceId(): String = if (isReady()) runCatching { withFeedbackHandle { h -> nativeDeviceId(h) }.orEmpty() }.getOrDefault("") else ""

    data class BindPopProof(
        val publicKeyHex: String,
        val bindTimestamp: Long,
        val bindSignatureHex: String,
    )

    fun signBindPop(accountId: String): BindPopProof? {
        if (!isReady() || accountId.isBlank()) return null
        val raw = runCatching { withFeedbackHandle { h -> nativeSignBindPop(h, accountId.trim()) } }.getOrNull() ?: return null
        return runCatching {
            val obj = org.json.JSONObject(raw)
            val pk = obj.optString("public_key_hex", "")
            val ts = obj.optLong("bind_timestamp", 0L)
            val sig = obj.optString("bind_signature_hex", "")
            if (pk.isNotEmpty() && ts > 0L && sig.isNotEmpty()) BindPopProof(pk, ts, sig) else null
        }.getOrNull()
    }

    fun setAssistCode(code: String?) {
        if (isReady()) runCatching { withFeedbackHandle { h -> nativeSetAssistCode(h, code?.trim()?.takeIf { it.isNotEmpty() }) } }
    }

    fun setAllowPureRelay(allow: Boolean) {
        if (isReady()) runCatching { withFeedbackHandle { h -> nativeSetAllowPureRelay(h, allow) } }
    }

    fun setAllowCfRelay(allow: Boolean) {
        if (isReady()) runCatching { withFeedbackHandle { h -> nativeSetAllowCfRelay(h, allow) } }
    }

    fun setCellularNetwork(isCellular: Boolean) {
        if (isReady()) runCatching { withFeedbackHandle { h -> nativeSetCellularNetwork(h, isCellular) } }
    }

    fun setForceTakeover(enable: Boolean) {
        if (isReady()) runCatching { withFeedbackHandle { h -> nativeSetForceTakeover(h, enable) } }
    }

    fun setSenderName(name: String) {
        val trimmed = name.trim()
        if (isReady() && trimmed.isNotEmpty()) runCatching { withFeedbackHandle { h -> nativeSetSenderName(h, trimmed) } }
    }

    internal fun submitAssistCode(code: String, t: AssistTicket): Int =
        withFeedbackHandle { nativeSubmitAssistCodeForTransport(it, code, t.epoch, t.attempt, t.challenge) } ?: -1

    fun connect(
        generation: Long,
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
            disconnectLocked(desktopOnly = true)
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
            connectionGeneration = generation
            cbCtx = nativeConnect(handle, hubUrl, targetId, stunAddr, forceRelay, relayAssist, listener)
            if (cbCtx == 0L) listener.onState(STATE_ERROR, "", "无法建立连接，请重试")
        }
    }

    fun sendMouseAbs(x: Float, y: Float) { if (isReady()) withFeedbackHandle { h -> nativeSendMouseAbs(h, x, y) } }
    fun sendMouseRel(dx: Int, dy: Int) { if (isReady()) withFeedbackHandle { h -> nativeSendMouseRel(h, dx, dy) } }
    fun sendMouseButton(button: Int, pressed: Boolean) { if (isReady()) withFeedbackHandle { h -> nativeSendMouseButton(h, button, pressed) } }
    fun sendMouseButtonAt(x: Float, y: Float, button: Int, pressed: Boolean) { if (isReady()) withFeedbackHandle { h -> nativeSendMouseButtonAt(h, x, y, button, pressed) } }
    fun sendMouseWheel(dx: Int, dy: Int) { if (isReady()) withFeedbackHandle { h -> nativeSendMouseWheel(h, dx, dy) } }
    fun sendTouchFrame(ids: IntArray, phases: ByteArray, xs: FloatArray, ys: FloatArray) {
        if (isReady() && ids.isNotEmpty()) withFeedbackHandle { h -> nativeSendTouchFrame(h, ids, phases, xs, ys) }
    }
    fun setVideoPaused(paused: Boolean) { if (isReady()) withFeedbackHandle { h -> nativeSetVideoPaused(h, paused) } }
    fun sendKey(vk: Int, scan: Int, pressed: Boolean) { if (isReady()) withFeedbackHandle { h -> nativeSendKey(h, vk, scan, pressed) } }
    fun sendText(text: String): Int {
        if (!isReady() || text.isEmpty() || '\u0000' in text) return 0
        if (text.length > 128 * 1024) return -1
        return withFeedbackHandle { h -> nativeSendText(h, text.encodeToByteArray()) } ?: -1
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
        if (isReady()) withFeedbackHandle { h -> nativeSendGamepad(h, slot, buttons, leftTrigger, rightTrigger, leftX, leftY, rightX, rightY) }
    }
    fun sendClipboard(text: String) {
        if (isReady() && '\u0000' !in text) withFeedbackHandle { h -> nativeSendClipboard(h, text.encodeToByteArray()) }
    }
    internal fun setMicGeneration(stamp: DecoderTransport, generation: Long, enabled: Boolean): Int =
        runCatching { withFeedbackHandle { nativeSetMicGenerationForTransport(it, stamp.epoch, stamp.attempt, generation, enabled) } ?: 1 }.getOrDefault(-1)
    internal fun sendMicPcm(stamp: DecoderTransport, generation: Long, pcm: ShortArray): Int =
        runCatching { withFeedbackHandle { nativeSendMicPcmForTransportGeneration(it, pcm, stamp.epoch, stamp.attempt, generation) } ?: 1 }.getOrDefault(-1)
    fun requestIdr() { if (isReady()) withFeedbackHandle { h -> nativeRequestIdr(h) } }
    fun setVideoCaps(codecMask: Int, maxWidth: Int, maxHeight: Int, maxFps: Int) {
        if (isReady()) withFeedbackHandle { h -> nativeSetVideoCaps(h, codecMask, maxWidth, maxHeight, maxFps) }
    }
    fun setQualityIntent(mode: Int, manualBitrateKbps: Int = 0, maxFps: Int = 60, manualScalePct: Int = 100, allow444: Boolean = false) {
        if (isReady()) withFeedbackHandle { h -> nativeSetQualityIntent(h, mode, manualBitrateKbps, maxFps, manualScalePct, allow444) }
    }
    fun reportThermalState(level: Int) {
        if (isReady()) withFeedbackHandle { h -> nativeReportThermalState(h, level) }
    }
    fun notifyNetworkChanged() {
        // Although this ABI has no handle argument, it changes process-global
        // route state. An already retired Activity must not broadcast it.
        runCatching { withFeedbackHandle { nativeNotifyNetworkChanged() } }
    }
    fun requestCodecFallback(fromCodec: Int, toCodec: Int, reason: String) {
        if (isReady()) withFeedbackHandle { h -> nativeRequestCodecFallback(h, fromCodec, toCodec, reason) }
    }
    fun sendHostCommand(action: Int, enabled: Boolean, arg: String = "") {
        DevTelemetry.log("INFO", "ffi.host_cmd", "cmd_$action", "ok", phase = "CONNECTED", data = mapOf("enabled" to enabled, "arg_len" to arg.length))
        if (isReady()) withFeedbackHandle { h -> nativeSendHostCommand(h, action, enabled, arg) }
    }
    fun sendAnnotationStroke(strokeId: Long, colorArgb: Int, thickness: Float, pointsXy: FloatArray) {
        if (isReady() && pointsXy.size >= 2) {
            withFeedbackHandle { h -> nativeSendAnnotationStroke(h, strokeId, colorArgb, thickness, pointsXy) }
        }
    }
    fun clearAnnotations() {
        if (isReady()) withFeedbackHandle { h -> nativeClearAnnotations(h) }
    }

    internal fun toolsGeneration(): Long = withFeedbackHandle { nativeToolsGeneration(it) } ?: -1L

    fun fileList(hubUrl: String, targetId: String, remotePath: String, forceRelay: Boolean = false, toolsGeneration: Long): String {
        if (!isReady()) return "{\"error\":\"底层通信引擎未就绪\"}"
        return listDirPage(hubUrl, targetId, remotePath, 0, 2000, "", forceRelay, toolsGeneration)
    }

    fun listDirPage(
        hubUrl: String,
        targetId: String,
        remotePath: String,
        cursor: Int = 0,
        limit: Int = 500,
        query: String = "",
        forceRelay: Boolean = false, toolsGeneration: Long): String {
        if (toolsGeneration < 0L) return "{\"error\":\"账户已变更\",\"error_kind\":\"scope_changed\"}"
        if (!isReady()) return "{\"error\":\"底层通信引擎未就绪\",\"error_kind\":\"io_error\"}"
        return runCatching {
            withToolHandle { h -> nativeListDirPageForToolsGeneration(h, hubUrl, targetId, remotePath, cursor, limit, query, forceRelay, toolsGeneration) }
        }.getOrElse {
            "{\"error\":\"${it.message ?: "列表读取失败"}\",\"error_kind\":\"io_error\"}"
        }
    }

    fun enableFileHost(hubUrl: String, fileRoot: String, stunAddr: String? = null): Boolean {
        if (!isReady()) return false
        return runCatching { withToolHandle { h -> nativeEnableFileHost(h, hubUrl, fileRoot, stunAddr) } == 0 }
            .getOrDefault(false)
    }

    fun disableFileHost() {
        if (isReady()) runCatching { withToolHandle { h -> nativeDisableFileHost(h) } }
    }

    fun fileDownload(
        hubUrl: String,
        targetId: String,
        remotePath: String,
        localPath: String,
        forceRelay: Boolean = false, toolsGeneration: Long): Result<Long> {
        if (toolsGeneration < 0L || !isReady()) return Result.failure(IllegalStateException("工具会话已失效"))
        val res = runCatching { withToolHandle { h -> nativeFileDownloadForToolsGeneration(h, hubUrl, targetId, remotePath, localPath, forceRelay, toolsGeneration) } }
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
        forceRelay: Boolean = false, toolsGeneration: Long): Result<Long> {
        if (toolsGeneration < 0L || !isReady()) return Result.failure(IllegalStateException("工具会话已失效"))
        val res = runCatching { withToolHandle { h -> nativeFileUploadForToolsGeneration(h, hubUrl, targetId, localPath, remotePath, forceRelay, toolsGeneration) } }
            .getOrElse { return Result.failure(it) }
        return when {
            res.startsWith("OK:") -> Result.success(res.removePrefix("OK:").toLongOrNull() ?: 0L)
            res == "PAUSED" -> Result.success(-2L)
            else -> Result.failure(IllegalStateException(res.removePrefix("ERR:")))
        }
    }

    fun pauseFileTransfer(toolsGeneration: Long) {
        if (toolsGeneration >= 0L && isReady()) runCatching { withToolHandle { h -> nativeFilePauseForToolsGeneration(h, toolsGeneration) } }
    }

    fun ptyOpen(
        hubUrl: String,
        targetId: String,
        sessionId: String = "mobile-main",
        cols: Int = 80,
        rows: Int = 24,
        forceRelay: Boolean = false,
        requestTicket: Long,
    ): Int {
        if (!isReady() || requestTicket <= 0) return -1
        return runCatching { withToolHandle { h -> nativePtyOpenWithTicket(h, hubUrl, targetId, sessionId, cols, rows, forceRelay, requestTicket) } }
            .getOrDefault(-1)
    }

    fun ptyWrite(data: String, ticket: Long): Int = if (ticket > 0 && isReady()) runCatching { withToolHandle { h -> nativePtyWriteWithTicket(h, data, ticket) } }.getOrDefault(-1) else -1
    fun ptyResize(cols: Int, rows: Int, ticket: Long): Int = if (ticket > 0 && isReady()) runCatching { withToolHandle { h -> nativePtyResizeWithTicket(h, cols, rows, ticket) } }.getOrDefault(-1) else -1
    fun ptyClose(ticket: Long) { if (ticket > 0L && isReady()) runCatching { withToolHandle { h -> nativePtyCloseWithTicket(h, ticket) } } }

    fun portForwardStart(
        hubUrl: String,
        targetId: String,
        localPort: Int,
        remoteHost: String,
        remotePort: Int,
        forceRelay: Boolean = false, toolsGeneration: Long): Result<Pair<Int, String>> {
        if (toolsGeneration < 0L || !isReady()) return Result.failure(IllegalStateException("工具会话已失效"))
        val res = runCatching {
            withToolHandle { h -> nativePortForwardStartForToolsGeneration(h, hubUrl, targetId, localPort, remoteHost, remotePort, forceRelay, toolsGeneration) }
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

    fun portForwardStop(localPort: Int, toolsGeneration: Long): Boolean {
        if (toolsGeneration < 0L || !isReady()) return false
        return runCatching { withToolHandle { h -> nativePortForwardStopForToolsGeneration(h, localPort, toolsGeneration) } == 0 }.getOrDefault(false)
    }

    fun startAutoTest(): Int {
        if (!isReady()) return -1
        return runCatching { withFeedbackHandle { h -> nativeStartAutoTest(h) } ?: -1 }.getOrDefault(-1)
    }

    fun stopAutoTest() {
        if (isReady()) runCatching { withFeedbackHandle { h -> nativeStopAutoTest(h) } }
    }

    fun autoTestStatusJson(): String {
        if (!isReady()) return "{}"
        return runCatching { withFeedbackHandle { h -> nativeAutoTestStatus(h) } ?: "{}" }.getOrDefault("{}")
    }

    fun recordOutput(event: Int, ageNs: Long) {
        if (isReady()) withFeedbackHandle { h -> nativeRecordOutput(h, event, ageNs) }
    }
    fun recordDecodePresent(decMs: Float, presentMs: Float) {
        if (isReady()) runCatching { withFeedbackHandle { h -> nativeRecordDecodePresent(h, decMs, presentMs) } }
    }

    private fun disconnectLocked(desktopOnly: Boolean = false, allowClosing: Boolean = false) {
        val oldCtx = cbCtx
        if (!nativeLoaded || handle == 0L || (!allowClosing && feedbackLifetime.isClosing) || (desktopOnly && oldCtx == 0L)) return
        cbCtx = 0L
        if (oldCtx != 0L) DevTelemetry.log("INFO", "ffi.session", "disconnect", "ok", phase = "DISCONNECTING")
        if (desktopOnly) nativeDisconnectDesktop(handle, oldCtx) else {
            // A delayed IO task from before log-out must not reopen a terminal after global teardown.
            nativePtyCloseWithTicket(handle, PtyEventGate.nextBarrier())
            nativeDisconnect(handle, oldCtx)
        }
    }

    fun disconnectIfCurrent(expectedGeneration: Long) {
        synchronized(nativeLock) {
            if (connectionGeneration == expectedGeneration) disconnectLocked(desktopOnly = true)
        }
    }

    fun disconnect() {
        synchronized(nativeLock) {
            disconnectLocked()
        }
    }

    fun destroy() {
        // The close CAS is outside nativeLock: a slow in-flight connect or
        // callback drain cannot block Activity.onDestroy(). Original handle is
        // owned by this object and cannot be replaced by another Activity.
        val original = handle
        feedbackLifetime.close(original, cancel = {
            synchronized(nativeLock) {
                try {
                    disconnectLocked(allowClosing = true)
                } finally {
                    val oldEvt = eventCtx
                    eventCtx = 0L
                    if (nativeLoaded && original != 0L && oldEvt != 0L) {
                        runCatching { nativeClearEventListener(original, oldEvt) }
                    }
                    handle = 0L
                }
            }
        }, enqueue = { cleanup ->
            Thread(cleanup, "qlink-native-retire").apply { isDaemon = true }.start()
        }, destroy = { old -> runCatching { nativeDestroy(old) } })
    }

    private external fun nativeDisconnectDesktop(handle: Long, ctx: Long)
    private external fun nativeSubmitAssistCodeForTransport(handle: Long, code: String, epoch: Long, attempt: Long, challenge: Long): Int
    private external fun nativeTransportAttempt(handle: Long, epoch: Long): Long
    private external fun nativeRetryStartupRelay(handle: Long, epoch: Long, attempt: Long): Boolean
    private external fun nativeScopedIdr(handle: Long, epoch: Long, attempt: Long)
    private external fun nativeScopedFallback(handle: Long, from: Int, to: Int, reason: String, epoch: Long, attempt: Long)
    private external fun nativeScopedOutput(handle: Long, event: Int, age: Long, epoch: Long, attempt: Long)
    private external fun nativeScopedTiming(handle: Long, dec: Float, present: Float, epoch: Long, attempt: Long)
    private external fun nativeConnectionEpoch(handle: Long): Long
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
    private external fun nativeSetMicGenerationForTransport(handle: Long, epoch: Long, attempt: Long, generation: Long, enabled: Boolean): Int
    private external fun nativeSendMicPcmForTransportGeneration(handle: Long, pcm: ShortArray, epoch: Long, attempt: Long, generation: Long): Int
    private external fun nativeSendMicPcmForTransport(handle: Long, pcm: ShortArray, epoch: Long, attempt: Long): Int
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
    private external fun nativeToolsGeneration(handle: Long): Long
    private external fun nativeFileListForToolsGeneration(handle: Long, hubUrl: String, targetId: String, remotePath: String, forceRelay: Boolean, toolsGeneration: Long): String
    private external fun nativeListDirPageForToolsGeneration(
        handle: Long,
        hubUrl: String,
        targetId: String,
        remotePath: String,
        cursor: Int,
        limit: Int,
        query: String,
        forceRelay: Boolean, toolsGeneration: Long): String
    private external fun nativeFileDownloadForToolsGeneration(handle: Long, hubUrl: String, targetId: String, remotePath: String, localPath: String, forceRelay: Boolean, toolsGeneration: Long): String
    private external fun nativeFileUploadForToolsGeneration(handle: Long, hubUrl: String, targetId: String, localPath: String, remotePath: String, forceRelay: Boolean, toolsGeneration: Long): String
    private external fun nativeFilePauseForToolsGeneration(handle: Long, toolsGeneration: Long): Int
    private external fun nativePortForwardStartForToolsGeneration(handle: Long, hubUrl: String, targetId: String, localPort: Int, remoteHost: String, remotePort: Int, forceRelay: Boolean, toolsGeneration: Long): String
    private external fun nativePortForwardStopForToolsGeneration(handle: Long, localPort: Int, toolsGeneration: Long): Int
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
    private external fun nativePtyOpenWithTicket(handle: Long, hubUrl: String, targetId: String, sessionId: String, cols: Int, rows: Int, forceRelay: Boolean, requestTicket: Long): Int
    private external fun nativePtyWriteWithTicket(handle: Long, data: String, ticket: Long): Int
    private external fun nativePtyResizeWithTicket(handle: Long, cols: Int, rows: Int, ticket: Long): Int
    private external fun nativePtyCloseWithTicket(handle: Long, ticket: Long)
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
