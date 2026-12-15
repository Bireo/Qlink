package io.qlink.viewer.host

import android.Manifest
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.content.pm.ServiceInfo
import android.media.projection.MediaProjectionManager
import android.os.Build
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.util.Log
import androidx.core.app.NotificationCompat
import androidx.core.content.ContextCompat
import io.qlink.viewer.LowLatencyAudioPlayer
import io.qlink.viewer.MainActivity
import io.qlink.viewer.R
import org.json.JSONObject
import java.io.File

/**
 * Pure standard non-Root Android ForegroundService hosting Qlink Mobile-to-Mobile sessions.
 *
 * Lifecycle:
 * - Started after user grants standard `MediaProjection` permission via `MainActivity`.
 * - Registers device online with `qlink-hub` via `QlinkHostNative` sharing the device's
 *   permanent Ed25519 identity.
 * - Handles graded authorization (same-account fast connect vs assist-code manual approval),
 *   zero-copy H.264 screen encoding, bidirectional audio talk, clipboard sync, remote annotations,
 *   and always-visible safety capsule.
 */
class QlinkHostService : Service() {

    companion object {
        private const val TAG = "QlinkHostService"
        private const val CHANNEL_ID = "qlink_mobile_host"
        private const val NOTIF_ID = 21901

        const val ACTION_START = "io.qlink.viewer.host.START"
        const val ACTION_STOP = "io.qlink.viewer.host.STOP"
        const val EXTRA_HUB_WS_URL = "hub_ws_url"
        const val EXTRA_DEVICE_NAME = "device_name"
        const val EXTRA_RESULT_CODE = "mp_result_code"
        const val EXTRA_RESULT_DATA = "mp_result_data"

        @Volatile
        private var activeService: QlinkHostService? = null

        fun startHosting(
            context: Context,
            hubWsUrl: String,
            deviceName: String,
            resultCode: Int,
            resultData: Intent,
        ) {
            val intent = Intent(context, QlinkHostService::class.java).apply {
                action = ACTION_START
                putExtra(EXTRA_HUB_WS_URL, hubWsUrl)
                putExtra(EXTRA_DEVICE_NAME, deviceName)
                putExtra(EXTRA_RESULT_CODE, resultCode)
                putExtra(EXTRA_RESULT_DATA, resultData)
            }
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                context.startForegroundService(intent)
            } else {
                context.startService(intent)
            }
        }

        fun stopHosting(context: Context) {
            activeService?.shutdownInternal()
            context.stopService(Intent(context, QlinkHostService::class.java))
        }

        fun respondIncomingRequest(sessionId: String, accept: Boolean, grantedRole: Int) {
            MobileHostStateStore.pendingApproval = null
            activeService?.hostNative?.respondRequest(sessionId, accept, grantedRole)
        }

        fun kickActiveSession() {
            activeService?.hostNative?.kickSession(null)
        }

        fun setPrivacyPaused(paused: Boolean) {
            MobileHostStateStore.privacyPaused = paused
            notifyStatusChanged()
        }

        fun updateAssistCodeIfRunning(code: String) {
            activeService?.hostNative?.setAssistCode(code)
        }

        fun setSameAccountAutoApprove(allow: Boolean) {
            MobileHostStateStore.sameAccountAutoApprove = allow
            activeService?.hostNative?.setSameAccountAutoApprove(allow)
        }

        fun onAccessibilityAvailabilityChanged(enabled: Boolean) {
            MobileHostStateStore.accessibilityEnabled = enabled
            notifyStatusChanged()
        }

        fun notifyStatusChanged() {
            activeService?.pushLatestHostStatus()
        }
    }

    private val mainHandler = Handler(Looper.getMainLooper())
    private var hostNative: QlinkHostNative? = null
    private var screenEncoder: AndroidScreenEncoder? = null
    private var audioCapture: AndroidHostAudioCapture? = null
    private val viewerAudioPlayer = LowLatencyAudioPlayer()
    private var clipboardManager: ClipboardManager? = null
    private var lastRemoteClipText: String = ""

    private val clipboardListener = ClipboardManager.OnPrimaryClipChangedListener {
        if (MobileHostStateStore.activeSessionId == null) return@OnPrimaryClipChangedListener
        val text = runCatching {
            clipboardManager?.primaryClip?.getItemAt(0)?.coerceToText(this)?.toString().orEmpty()
        }.getOrDefault("")
        if (text.isNotEmpty() && text != lastRemoteClipText) {
            hostNative?.sendClipboard(text)
        }
    }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onCreate() {
        super.onCreate()
        activeService = this
        ensureNotificationChannel()
        clipboardManager = getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager
        runCatching { clipboardManager?.addPrimaryClipChangedListener(clipboardListener) }
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (intent?.action == ACTION_STOP) {
            shutdownInternal()
            stopSelf()
            return START_NOT_STICKY
        }

        val hubWsUrl = intent?.getStringExtra(EXTRA_HUB_WS_URL).orEmpty()
        val deviceName = intent?.getStringExtra(EXTRA_DEVICE_NAME).orEmpty().ifBlank { Build.MODEL ?: "Android" }
        val resCode = intent?.getIntExtra(EXTRA_RESULT_CODE, -1) ?: -1
        @Suppress("DEPRECATION")
        val resData: Intent? = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            intent?.getParcelableExtra(EXTRA_RESULT_DATA, Intent::class.java)
        } else {
            intent?.getParcelableExtra(EXTRA_RESULT_DATA)
        }

        if (hubWsUrl.isBlank() || resData == null) {
            Log.w(TAG, "Missing hub URL or MediaProjection grant")
            stopSelf()
            return START_NOT_STICKY
        }

        promoteToForeground("本机被控待机中 · 等待连接")

        val mpm = getSystemService(Context.MEDIA_PROJECTION_SERVICE) as MediaProjectionManager
        val projection = runCatching { mpm.getMediaProjection(resCode, resData) }
            .onFailure { Log.e(TAG, "getMediaProjection failed", it) }
            .getOrNull()

        if (projection == null) {
            MobileHostStateStore.hostEnabled = false
            MobileHostStateStore.hostStateCode = MobileHostCaps.HOST_STATE_ERROR
            MobileHostStateStore.hostStateDetail = "录屏授权已失效，请重新开启"
            stopSelf()
            return START_NOT_STICKY
        }

        MobileHostStateStore.hasProjectionGrant = true
        MobileHostStateStore.refreshAccessibilityStatus(this)

        // Share the exact same permanent Ed25519 device identity file as QlinkNative Viewer!
        val identityPath = File(filesDir, "qlink_identity.key").absolutePath
        val native = QlinkHostNative(identityPath, "android")
        if (!native.isReady()) {
            projection.stop()
            MobileHostStateStore.hostEnabled = false
            MobileHostStateStore.hostStateCode = MobileHostCaps.HOST_STATE_ERROR
            MobileHostStateStore.hostStateDetail = "底层原生库加载失败"
            stopSelf()
            return START_NOT_STICKY
        }

        hostNative?.destroy()
        hostNative = native
        native.setAssistCode(MobileHostStateStore.assistCode)
        native.setSameAccountAutoApprove(MobileHostStateStore.sameAccountAutoApprove)

        screenEncoder?.release()
        screenEncoder = AndroidScreenEncoder(
            context = this,
            mediaProjection = projection,
            onEncodedFrame = { codec, kf, ts, rot, data, len ->
                hostNative?.pushVideoNalu(codec, kf, ts, rot, data, len)
            },
            onDimensionsChanged = { _, _, _ ->
                pushLatestHostStatus()
            },
            onProjectionStopped = {
                mainHandler.post {
                    MobileHostStateStore.hasProjectionGrant = false
                    shutdownInternal()
                    stopSelf()
                }
            },
        )

        audioCapture?.stop()
        audioCapture = AndroidHostAudioCapture(
            context = this,
            mediaProjection = projection,
            onPcmFrame = { sr, ch, pcm, count ->
                hostNative?.pushAudioPcm(sr, ch, pcm, count)
            },
        )

        val ok = native.start(
            hubWsUrl = hubWsUrl,
            deviceName = deviceName,
            capsMask = currentCapabilitiesMask(),
            listener = hostListener,
        )
        if (!ok) {
            shutdownInternal()
            stopSelf()
            return START_NOT_STICKY
        }

        MobileHostStateStore.hostEnabled = true
        return START_NOT_STICKY
    }

    private fun currentCapabilitiesMask(): Int {
        var mask = MobileHostCaps.CAP_AUDIO_CAPTURE
        if (QlinkAccessibilityService.instance != null || MobileHostStateStore.isAccessibilityServiceEnabled(this)) {
            mask = mask or MobileHostCaps.CAP_TOUCH_INJECT or
                MobileHostCaps.CAP_MOBILE_NAV or
                MobileHostCaps.CAP_ANNOTATION_OVERLAY
        }
        return mask
    }

    private fun pushLatestHostStatus() {
        val enc = screenEncoder
        hostNative?.updateStatus(
            width = enc?.currentWidth ?: 720,
            height = enc?.currentHeight ?: 1280,
            fps = 60,
            bitrateKbps = 4000,
            rotationDeg = enc?.currentRotationDeg ?: 0,
            privacyPaused = MobileHostStateStore.privacyPaused,
            secureBlocked = MobileHostStateStore.secureBlocked,
            capsMask = currentCapabilitiesMask(),
        )
    }

    private val hostListener = object : QlinkHostListener {
        override fun onHostState(stateCode: Int, detail: String) {
            mainHandler.post {
                MobileHostStateStore.hostStateCode = stateCode
                MobileHostStateStore.hostStateDetail = when (stateCode) {
                    MobileHostCaps.HOST_STATE_READY -> "已就绪 · 等待连接"
                    MobileHostCaps.HOST_STATE_IN_SESSION -> "正在被 $detail 连接"
                    MobileHostCaps.HOST_STATE_STARTING -> "正在连接信令服务器..."
                    MobileHostCaps.HOST_STATE_ERROR -> "连接异常: $detail"
                    else -> "未开启"
                }
                updateNotificationText(MobileHostStateStore.hostStateDetail)
            }
        }

        override fun onIncomingRequest(
            sessionId: String,
            viewerName: String,
            viewerPlatform: String,
            sameAccount: Boolean,
        ) {
            mainHandler.post {
                MobileHostStateStore.pendingApproval = PendingHostApproval(
                    sessionId = sessionId,
                    viewerName = viewerName,
                    viewerPlatform = viewerPlatform,
                    sameAccount = sameAccount,
                )
                updateNotificationText("$viewerName 请求连接本机，请打开 Qlink 确认")
            }
        }

        override fun onSessionEvent(eventJson: String) {
            mainHandler.post {
                runCatching {
                    val obj = JSONObject(eventJson)
                    when (obj.optString("type")) {
                        "session_started" -> {
                            val sid = obj.optString("session_id")
                            val vname = obj.optString("viewer_name", "伙伴设备")
                            val vplat = obj.optString("viewer_platform", "mobile")
                            val role = obj.optInt("role", MobileHostCaps.ROLE_VIEWER)
                            MobileHostStateStore.activeSessionId = sid
                            MobileHostStateStore.activeViewerName = vname
                            MobileHostStateStore.activeViewerPlatform = vplat
                            MobileHostStateStore.activeSessionRole = role
                            MobileHostStateStore.activeSessionStartedAtMs = System.currentTimeMillis()
                            MobileHostStateStore.privacyPaused = false
                            viewerAudioPlayer.resetForNewSession()
                            screenEncoder?.startStreaming()
                            audioCapture?.start(includeMicrophoneFallback = true)
                            QlinkAccessibilityService.instance?.showSafetyCapsule(
                                viewerName = vname,
                                isController = role == MobileHostCaps.ROLE_CONTROLLER,
                            )
                            pushLatestHostStatus()
                        }
                        "session_ended" -> {
                            val dur = if (MobileHostStateStore.activeSessionStartedAtMs > 0L) {
                                (System.currentTimeMillis() - MobileHostStateStore.activeSessionStartedAtMs) / 1000L
                            } else 0L
                            screenEncoder?.stopStreaming()
                            audioCapture?.stop()
                            QlinkAccessibilityService.instance?.removeSafetyCapsule()
                            MobileHostStateStore.recordSessionEnded(dur)
                            updateNotificationText("本机被控待机中 · 等待连接")
                        }
                    }
                }
            }
        }

        override fun onTouchJson(touchJson: String) {
            QlinkAccessibilityService.instance?.handleRemoteTouchJson(touchJson)
        }

        override fun onTextInput(utf8Text: String) {
            QlinkAccessibilityService.instance?.injectText(utf8Text)
        }

        override fun onMobileAction(action: String, enabled: Boolean) {
            QlinkAccessibilityService.instance?.handleMobileAction(action)
        }

        override fun onAnnotationJson(annotationJson: String) {
            QlinkAccessibilityService.instance?.handleAnnotationJson(annotationJson)
        }

        override fun onClipboard(utf8Text: String) {
            mainHandler.post {
                lastRemoteClipText = utf8Text
                runCatching {
                    clipboardManager?.setPrimaryClip(ClipData.newPlainText("qlink_remote", utf8Text))
                }
            }
        }

        override fun onViewerAudioPcm(sampleRate: Int, channels: Int, pcm: ShortArray) {
            viewerAudioPlayer.writePcm(sampleRate, channels, pcm)
        }

        override fun onEncoderConfig(bitrateKbps: Int, fps: Int, requestIdr: Boolean) {
            screenEncoder?.updateEncoderConfig(bitrateKbps, fps, requestIdr)
        }
    }

    private fun promoteToForeground(contentText: String) {
        val notif = buildNotification(contentText)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            val hasMicPerm = ContextCompat.checkSelfPermission(this, Manifest.permission.RECORD_AUDIO) ==
                PackageManager.PERMISSION_GRANTED
            val types = ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PROJECTION or
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R && hasMicPerm) {
                    ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE
                } else 0
            startForeground(NOTIF_ID, notif, types)
        } else {
            startForeground(NOTIF_ID, notif)
        }
    }

    private fun updateNotificationText(text: String) {
        val nm = getSystemService(Context.NOTIFICATION_SERVICE) as? NotificationManager
        nm?.notify(NOTIF_ID, buildNotification(text))
    }

    private fun buildNotification(text: String): Notification {
        val openIntent = PendingIntent.getActivity(
            this,
            0,
            Intent(this, MainActivity::class.java).apply { flags = Intent.FLAG_ACTIVITY_SINGLE_TOP },
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
        val stopIntent = PendingIntent.getService(
            this,
            1,
            Intent(this, QlinkHostService::class.java).apply { action = ACTION_STOP },
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
        return NotificationCompat.Builder(this, CHANNEL_ID)
            .setSmallIcon(R.mipmap.ic_launcher)
            .setContentTitle("Qlink 本机被控服务")
            .setContentText(text)
            .setOngoing(true)
            .setContentIntent(openIntent)
            .addAction(0, "停止被控", stopIntent)
            .build()
    }

    private fun ensureNotificationChannel() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            val nm = getSystemService(Context.NOTIFICATION_SERVICE) as? NotificationManager ?: return
            val ch = NotificationChannel(CHANNEL_ID, "Qlink 手机被控服务", NotificationManager.IMPORTANCE_LOW)
            nm.createNotificationChannel(ch)
        }
    }

    private fun shutdownInternal() {
        audioCapture?.stop()
        audioCapture = null
        screenEncoder?.release()
        screenEncoder = null
        hostNative?.destroy()
        hostNative = null
        viewerAudioPlayer.release()
        QlinkAccessibilityService.instance?.removeSafetyCapsule()
        mainHandler.post {
            MobileHostStateStore.hostEnabled = false
            MobileHostStateStore.hasProjectionGrant = false
            MobileHostStateStore.pendingApproval = null
            MobileHostStateStore.activeSessionId = null
            MobileHostStateStore.hostStateCode = MobileHostCaps.HOST_STATE_STOPPED
            MobileHostStateStore.hostStateDetail = "未开启"
        }
    }

    override fun onDestroy() {
        runCatching { clipboardManager?.removePrimaryClipChangedListener(clipboardListener) }
        shutdownInternal()
        if (activeService === this) activeService = null
        super.onDestroy()
    }
}
