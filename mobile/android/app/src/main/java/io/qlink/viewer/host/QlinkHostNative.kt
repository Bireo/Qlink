package io.qlink.viewer.host

import android.content.Context
import android.provider.Settings
import android.util.Log
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateListOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import io.qlink.viewer.QlinkNative
import java.security.SecureRandom

object MobileHostCaps {
    const val CAP_TOUCH_INJECT = 1 shl 0
    const val CAP_MOBILE_NAV = 1 shl 1
    const val CAP_AUDIO_CAPTURE = 1 shl 2
    const val CAP_ANNOTATION_OVERLAY = 1 shl 3
    // Reserved for P3 external BLE HID hardware controller
    const val CAP_EXTERNAL_HID = 1 shl 5

    const val HOST_STATE_STOPPED = 0
    const val HOST_STATE_STARTING = 1
    const val HOST_STATE_READY = 2
    const val HOST_STATE_IN_SESSION = 3
    const val HOST_STATE_ERROR = 4

    const val ROLE_CONTROLLER = 1
    const val ROLE_VIEWER = 2
}

interface QlinkHostListener {
    fun onHostState(stateCode: Int, detail: String)
    fun onIncomingRequest(sessionId: String, viewerName: String, viewerPlatform: String, sameAccount: Boolean)
    fun onSessionEvent(eventJson: String)
    fun onTouchJson(touchJson: String)
    fun onTextInput(utf8Text: String)
    fun onMobileAction(action: String, enabled: Boolean)
    fun onAnnotationJson(annotationJson: String)
    fun onClipboard(utf8Text: String)
    fun onViewerAudioPcm(sampleRate: Int, channels: Int, pcm: ShortArray)
    fun onEncoderConfig(bitrateKbps: Int, fps: Int, requestIdr: Boolean)
}

data class PendingHostApproval(
    val sessionId: String,
    val viewerName: String,
    val viewerPlatform: String,
    val sameAccount: Boolean,
    val requestedAtMs: Long = System.currentTimeMillis(),
)

data class HostAuditRecord(
    val viewerName: String,
    val viewerPlatform: String,
    val roleLabel: String,
    val startedAtMs: Long,
    val durationSec: Long,
)

/**
 * Single observable UI & service state store for Android Mobile Host mode.
 */
object MobileHostStateStore {
    private val rng = SecureRandom()

    var hostEnabled by mutableStateOf(false)
    var hostStateCode by mutableIntStateOf(MobileHostCaps.HOST_STATE_STOPPED)
    var hostStateDetail by mutableStateOf("未开启")
    var assistCode by mutableStateOf(generateSixDigitCode())
    var sameAccountAutoApprove by mutableStateOf(true)
    var autoRefreshAssistCode by mutableStateOf(true)

    var hasProjectionGrant by mutableStateOf(false)
    var accessibilityEnabled by mutableStateOf(false)
    var batteryOptIgnored by mutableStateOf(false)

    var pendingApproval by mutableStateOf<PendingHostApproval?>(null)
    var activeSessionId by mutableStateOf<String?>(null)
    var activeViewerName by mutableStateOf("")
    var activeViewerPlatform by mutableStateOf("")
    var activeSessionRole by mutableIntStateOf(MobileHostCaps.ROLE_VIEWER)
    var activeSessionStartedAtMs by mutableLongStateOf(0L)
    var privacyPaused by mutableStateOf(false)
    var secureBlocked by mutableStateOf(false)

    val auditRecords = mutableStateListOf<HostAuditRecord>()

    fun generateSixDigitCode(): String = (100_000 + rng.nextInt(900_000)).toString()

    fun rotateAssistCode(): String {
        val next = generateSixDigitCode()
        assistCode = next
        QlinkHostService.updateAssistCodeIfRunning(next)
        return next
    }

    fun refreshAccessibilityStatus(context: Context): Boolean {
        val enabled = isAccessibilityServiceEnabled(context)
        accessibilityEnabled = enabled
        return enabled
    }

    fun isAccessibilityServiceEnabled(context: Context): Boolean {
        return runCatching {
            val expected = "${context.packageName}/${QlinkAccessibilityService::class.java.name}"
            val shortExpected = "${context.packageName}/.host.QlinkAccessibilityService"
            val setting = Settings.Secure.getString(
                context.contentResolver,
                Settings.Secure.ENABLED_ACCESSIBILITY_SERVICES,
            ) ?: return false
            setting.split(':').any { it.equals(expected, ignoreCase = true) || it.equals(shortExpected, ignoreCase = true) }
        }.getOrDefault(false)
    }

    fun recordSessionEnded(durationSec: Long) {
        if (activeViewerName.isNotBlank()) {
            auditRecords.add(
                0,
                HostAuditRecord(
                    viewerName = activeViewerName,
                    viewerPlatform = activeViewerPlatform,
                    roleLabel = if (activeSessionRole == MobileHostCaps.ROLE_CONTROLLER) "远程操控" else "仅观看协作",
                    startedAtMs = activeSessionStartedAtMs,
                    durationSec = durationSec.coerceAtLeast(1L),
                ),
            )
            while (auditRecords.size > 20) {
                auditRecords.removeAt(auditRecords.lastIndex)
            }
        }
        activeSessionId = null
        activeViewerName = ""
        activeViewerPlatform = ""
        activeSessionStartedAtMs = 0L
        privacyPaused = false
        secureBlocked = false
        if (autoRefreshAssistCode) {
            rotateAssistCode()
        }
    }
}

class QlinkHostNative(identityPath: String?, platform: String = "android") {
    companion object {
        private const val TAG = "QlinkHostNative"

        @JvmStatic private external fun nativeCreate(identityPath: String?, platform: String): Long
        @JvmStatic private external fun nativeDeviceId(handle: Long): String
        @JvmStatic private external fun nativeSetAssistCode(handle: Long, code: String?)
        @JvmStatic private external fun nativeSetSameAccountAutoApprove(handle: Long, allow: Boolean)
        @JvmStatic private external fun nativeStart(
            handle: Long,
            hubWsUrl: String,
            deviceName: String,
            capsMask: Int,
            listener: QlinkHostListener,
        ): Long
        @JvmStatic private external fun nativeRespondRequest(
            handle: Long,
            sessionId: String,
            accept: Boolean,
            grantedRole: Int,
        ): Int
        @JvmStatic private external fun nativePushVideoNalu(
            handle: Long,
            codec: Int,
            keyframe: Boolean,
            rtpTs90k: Int,
            rotationDeg: Int,
            data: ByteArray,
            length: Int,
        ): Int
        @JvmStatic private external fun nativePushAudioPcm(
            handle: Long,
            sampleRate: Int,
            channels: Int,
            pcm: ShortArray,
            sampleCount: Int,
        ): Int
        @JvmStatic private external fun nativeSendClipboard(handle: Long, text: String)
        @JvmStatic private external fun nativeUpdateStatus(
            handle: Long,
            width: Int,
            height: Int,
            fps: Int,
            bitrateKbps: Int,
            rotationDeg: Int,
            privacyPaused: Boolean,
            secureBlocked: Boolean,
            capsMask: Int,
        )
        @JvmStatic private external fun nativeKickSession(handle: Long, sessionId: String?)
        @JvmStatic private external fun nativeStop(handle: Long, cbCtx: Long)
        @JvmStatic private external fun nativeDestroy(handle: Long, cbCtx: Long)
    }

    private var handle: Long = if (QlinkNative.nativeLoaded) {
        runCatching { nativeCreate(identityPath, platform) }
            .onFailure { Log.e(TAG, "nativeCreate failed", it) }
            .getOrDefault(0L)
    } else 0L

    private var cbCtx: Long = 0L

    fun isReady(): Boolean = QlinkNative.nativeLoaded && handle != 0L

    fun deviceId(): String = if (isReady()) runCatching { nativeDeviceId(handle) }.getOrDefault("") else ""

    fun setAssistCode(code: String?) {
        if (isReady()) runCatching { nativeSetAssistCode(handle, code) }
    }

    fun setSameAccountAutoApprove(allow: Boolean) {
        if (isReady()) runCatching { nativeSetSameAccountAutoApprove(handle, allow) }
    }

    fun start(hubWsUrl: String, deviceName: String, capsMask: Int, listener: QlinkHostListener): Boolean {
        if (!isReady()) return false
        stop()
        val ctx = runCatching { nativeStart(handle, hubWsUrl, deviceName, capsMask, listener) }.getOrDefault(0L)
        cbCtx = ctx
        return ctx != 0L
    }

    fun respondRequest(sessionId: String, accept: Boolean, grantedRole: Int): Int =
        if (isReady()) runCatching { nativeRespondRequest(handle, sessionId, accept, grantedRole) }.getOrDefault(-1) else -1

    fun pushVideoNalu(codec: Int, keyframe: Boolean, rtpTs90k: Int, rotationDeg: Int, data: ByteArray, length: Int): Int =
        if (isReady()) runCatching { nativePushVideoNalu(handle, codec, keyframe, rtpTs90k, rotationDeg, data, length) }.getOrDefault(-1) else -1

    fun pushAudioPcm(sampleRate: Int, channels: Int, pcm: ShortArray, sampleCount: Int): Int =
        if (isReady()) runCatching { nativePushAudioPcm(handle, sampleRate, channels, pcm, sampleCount) }.getOrDefault(-1) else -1

    fun sendClipboard(text: String) {
        if (isReady() && text.isNotEmpty()) runCatching { nativeSendClipboard(handle, text) }
    }

    fun updateStatus(
        width: Int,
        height: Int,
        fps: Int,
        bitrateKbps: Int,
        rotationDeg: Int,
        privacyPaused: Boolean,
        secureBlocked: Boolean,
        capsMask: Int,
    ) {
        if (isReady()) {
            runCatching {
                nativeUpdateStatus(handle, width, height, fps, bitrateKbps, rotationDeg, privacyPaused, secureBlocked, capsMask)
            }
        }
    }

    fun kickSession(sessionId: String? = null) {
        if (isReady()) runCatching { nativeKickSession(handle, sessionId) }
    }

    fun stop() {
        if (handle != 0L) {
            val ctx = cbCtx
            cbCtx = 0L
            runCatching { nativeStop(handle, ctx) }
        }
    }

    fun destroy() {
        val h = handle
        val ctx = cbCtx
        handle = 0L
        cbCtx = 0L
        if (h != 0L) {
            runCatching { nativeDestroy(h, ctx) }
        }
    }
}
