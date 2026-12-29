package io.qlink.viewer

import android.Manifest
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.IBinder
import androidx.core.app.NotificationCompat
import androidx.core.app.ServiceCompat
import androidx.core.content.ContextCompat

internal fun resolveKeepAliveForegroundServiceType(
    sdkInt: Int,
    micActive: Boolean,
    micPermissionGranted: Boolean,
): Int = when {
    sdkInt >= Build.VERSION_CODES.R && micActive && micPermissionGranted ->
        ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE
    sdkInt >= Build.VERSION_CODES.Q ->
        ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE
    else -> 0
}

/**
 * Multi-source tracker so concurrent file transfer UIs (e.g. full-screen `FileTransferScreen`
 * and in-session `LightFileTransferModal`) cannot clear each other's keep-alive lease on dispose.
 */
internal class KeepAliveFileTransferTracker {
    private val activeSources = LinkedHashMap<String, String>()

    val isActive: Boolean
        get() = activeSources.isNotEmpty()

    val currentLabel: String
        get() = activeSources.values.lastOrNull { it.isNotBlank() }.orEmpty()

    fun update(source: String, active: Boolean, label: String = "") {
        val key = source.ifBlank { QlinkKeepAliveService.FILE_SOURCE_DEFAULT }
        if (active) {
            activeSources[key] = label.trim()
        } else {
            activeSources.remove(key)
        }
    }

    fun clear() {
        activeSources.clear()
    }
}

/**
 * On-demand foreground service for active remote voice transmission, active file transfers,
 * and connected remote session keep-alive. Starts only when needed and stops immediately when idle.
 */
class QlinkKeepAliveService : Service() {

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onCreate() {
        super.onCreate()
        ensureNotificationChannel()
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        val action = intent?.action
        val liveNeedAlive: Boolean
        val liveSessionActive: Boolean
        val liveMicActive: Boolean
        val liveFileActive: Boolean
        val liveTargetName: String
        val liveFileLabel: String
        val startedViaFgs: Boolean
        synchronized(stateLock) {
            startedViaFgs = pendingStartForeground
            pendingStartForeground = false
            liveSessionActive = curSessionActive
            liveMicActive = curMicActive
            liveFileActive = curFileActive
            liveTargetName = curTargetName
            liveFileLabel = curFileLabel
            liveNeedAlive = liveSessionActive || liveMicActive || liveFileActive
        }
        val targetName = intent?.getStringExtra(EXTRA_TARGET_NAME).orEmpty().trim().ifEmpty { liveTargetName }
        val fileLabel = intent?.getStringExtra(EXTRA_FILE_LABEL).orEmpty().trim().ifEmpty { liveFileLabel }
        val fallbackFgsType = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE
        } else {
            0
        }
        val mediaPlaybackFgsType = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK
        } else {
            0
        }

        fun tryStartForegroundWithFallbacks(notif: Notification, primaryType: Int): Boolean {
            val types = LinkedHashSet<Int>(3).apply {
                add(primaryType)
                if (fallbackFgsType != 0) add(fallbackFgsType)
                if (mediaPlaybackFgsType != 0) add(mediaPlaybackFgsType)
            }
            for (t in types) {
                val n = if (t == primaryType) {
                    notif
                } else {
                    buildNotification(
                        micActive = false,
                        fileActive = liveFileActive,
                        targetName = targetName,
                        fileLabel = fileLabel,
                    )
                }
                val ok = runCatching {
                    ServiceCompat.startForeground(this, NOTIFICATION_ID, n, t)
                    true
                }.getOrDefault(false)
                if (ok) return true
            }
            return false
        }

        fun satisfyFgsContractBeforeStop() {
            if (!serviceRunning && startedViaFgs) {
                val placeholder = buildNotification(
                    micActive = false,
                    fileActive = false,
                    targetName = targetName,
                    fileLabel = fileLabel,
                )
                tryStartForegroundWithFallbacks(placeholder, fallbackFgsType)
            }
        }

        if (action == ACTION_STOP) {
            if (!liveNeedAlive) {
                satisfyFgsContractBeforeStop()
                stopAndClear(startId)
                return START_NOT_STICKY
            }
            // A newer start arrived after ACTION_STOP was queued; keep service alive if already foreground.
            if (serviceRunning) {
                return START_NOT_STICKY
            }
        }

        if (!liveNeedAlive) {
            satisfyFgsContractBeforeStop()
            stopAndClear(startId)
            return START_NOT_STICKY
        }

        val micActive = if (action == ACTION_STOP) liveMicActive else (intent?.getBooleanExtra(EXTRA_MIC_ACTIVE, liveMicActive) ?: liveMicActive)
        val fileActive = if (action == ACTION_STOP) liveFileActive else (intent?.getBooleanExtra(EXTRA_FILE_ACTIVE, liveFileActive) ?: liveFileActive)
        val sessionActive = if (action == ACTION_STOP) liveSessionActive else (intent?.getBooleanExtra(EXTRA_SESSION_ACTIVE, liveSessionActive) ?: liveSessionActive)

        if (!micActive && !fileActive && !sessionActive) {
            satisfyFgsContractBeforeStop()
            stopAndClear(startId)
            return START_NOT_STICKY
        }

        val hasMicPermission = ContextCompat.checkSelfPermission(
            this,
            Manifest.permission.RECORD_AUDIO,
        ) == PackageManager.PERMISSION_GRANTED
        val effectiveMic = micActive && hasMicPermission
        val notification = buildNotification(
            micActive = effectiveMic,
            fileActive = fileActive,
            targetName = targetName,
            fileLabel = fileLabel,
        )
        val fgsType = resolveKeepAliveForegroundServiceType(
            sdkInt = Build.VERSION.SDK_INT,
            micActive = micActive,
            micPermissionGranted = hasMicPermission,
        )

        val started = tryStartForegroundWithFallbacks(notification, fgsType)

        if (!started) {
            stopAndClear(startId)
        } else {
            val stillNeedAlive = synchronized(stateLock) {
                val alive = curSessionActive || curMicActive || curFileActive
                serviceRunning = alive
                alive
            }
            if (!stillNeedAlive) {
                stopAndClear(startId)
            }
        }
        return START_NOT_STICKY
    }

    override fun onDestroy() {
        synchronized(stateLock) {
            serviceRunning = false
            pendingStartForeground = false
        }
        runCatching {
            ServiceCompat.stopForeground(this, ServiceCompat.STOP_FOREGROUND_REMOVE)
        }
        super.onDestroy()
    }

    override fun onTaskRemoved(rootIntent: Intent?) {
        stopAndClear()
        super.onTaskRemoved(rootIntent)
    }

    private fun stopAndClear(startId: Int? = null) {
        synchronized(stateLock) {
            serviceRunning = false
        }
        runCatching {
            ServiceCompat.stopForeground(this, ServiceCompat.STOP_FOREGROUND_REMOVE)
        }
        if (startId != null) {
            stopSelf(startId)
        } else {
            stopSelf()
        }
    }

    private fun ensureNotificationChannel() {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.O) return
        val nm = getSystemService(Context.NOTIFICATION_SERVICE) as? NotificationManager ?: return
        val channel = NotificationChannel(
            CHANNEL_ID,
            CHANNEL_NAME,
            NotificationManager.IMPORTANCE_LOW,
        ).apply {
            description = "用于远程控制、语音传声与文件传输期间的后台连接保活"
            setShowBadge(false)
            enableLights(false)
            enableVibration(false)
            setSound(null, null)
        }
        nm.createNotificationChannel(channel)
    }

    private fun buildNotification(
        micActive: Boolean,
        fileActive: Boolean,
        targetName: String,
        fileLabel: String,
    ): Notification {
        val launchIntent = Intent(this, MainActivity::class.java).apply {
            flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
        }
        val contentIntent = PendingIntent.getActivity(
            this,
            0,
            launchIntent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )

        val title = when {
            micActive -> "Qlink 远程语音传输中"
            fileActive -> "Qlink 文件传输中"
            else -> "Qlink 远控连接保活"
        }
        val text = when {
            micActive && targetName.isNotEmpty() -> "正在向「$targetName」传输麦克风语音"
            micActive -> "正在进行远程语音传声"
            fileActive && fileLabel.isNotEmpty() -> fileLabel
            fileActive -> "正在保持后台文件传输稳定运行"
            targetName.isNotEmpty() -> "已连接到「$targetName」，轻点返回远控画面"
            else -> "远程控制会话连接中，轻点返回应用"
        }

        return NotificationCompat.Builder(this, CHANNEL_ID)
            .setSmallIcon(R.drawable.ic_stat_qlink)
            .setContentTitle(title)
            .setContentText(text)
            .setOngoing(true)
            .setOnlyAlertOnce(true)
            .setSilent(true)
            .setCategory(NotificationCompat.CATEGORY_SERVICE)
            .setPriority(NotificationCompat.PRIORITY_LOW)
            .setContentIntent(contentIntent)
            .build()
    }

    companion object {
        const val CHANNEL_ID = "qlink_session_channel"
        const val CHANNEL_NAME = "Qlink 远控与语音保活"
        const val NOTIFICATION_ID = 38443
        const val FILE_SOURCE_DEFAULT = "default"
        const val FILE_SOURCE_SCREEN = "screen"
        const val FILE_SOURCE_MODAL = "modal"

        private const val ACTION_START_OR_UPDATE = "io.qlink.viewer.action.KEEP_ALIVE_UPDATE"
        private const val ACTION_STOP = "io.qlink.viewer.action.KEEP_ALIVE_STOP"
        private const val EXTRA_MIC_ACTIVE = "extra_mic_active"
        private const val EXTRA_FILE_ACTIVE = "extra_file_active"
        private const val EXTRA_SESSION_ACTIVE = "extra_session_active"
        private const val EXTRA_TARGET_NAME = "extra_target_name"
        private const val EXTRA_FILE_LABEL = "extra_file_label"

        private val stateLock = Any()
        @Volatile
        private var serviceRunning = false
        private var pendingStartForeground = false
        private var curSessionActive = false
        private var curMicActive = false
        private val fileTransferTracker = KeepAliveFileTransferTracker()
        private var curTargetName = ""

        private val curFileActive: Boolean
            get() = fileTransferTracker.isActive

        private val curFileLabel: String
            get() = fileTransferTracker.currentLabel

        fun syncSessionState(
            context: Context,
            sessionActive: Boolean,
            micActive: Boolean,
            targetName: String = "",
        ) {
            synchronized(stateLock) {
                curSessionActive = sessionActive
                curMicActive = sessionActive && micActive
                if (targetName.isNotBlank()) curTargetName = targetName
                if (!sessionActive) curTargetName = ""
                applyStateLocked(context.applicationContext)
            }
        }

        fun setFileTransferActive(
            context: Context,
            active: Boolean,
            label: String = "",
            source: String = FILE_SOURCE_DEFAULT,
        ) {
            synchronized(stateLock) {
                fileTransferTracker.update(source = source, active = active, label = label)
                applyStateLocked(context.applicationContext)
            }
        }

        fun stopAll(context: Context) {
            synchronized(stateLock) {
                curSessionActive = false
                curMicActive = false
                fileTransferTracker.clear()
                curTargetName = ""
                stopServiceSafe(context.applicationContext)
            }
        }

        private fun applyStateLocked(appContext: Context) {
            val needAlive = curSessionActive || curMicActive || curFileActive
            if (!needAlive) {
                stopServiceSafe(appContext)
                return
            }
            val intent = Intent(appContext, QlinkKeepAliveService::class.java).apply {
                action = ACTION_START_OR_UPDATE
                putExtra(EXTRA_SESSION_ACTIVE, curSessionActive)
                putExtra(EXTRA_MIC_ACTIVE, curMicActive)
                putExtra(EXTRA_FILE_ACTIVE, curFileActive)
                putExtra(EXTRA_TARGET_NAME, curTargetName)
                putExtra(EXTRA_FILE_LABEL, curFileLabel)
            }
            // Prefer `startService` while the app is foregrounded: onStartCommand still promotes
            // to foreground via `startForeground()`, but if an Android 14-17 ROM rejects an FGS
            // type, Android will NOT kill the process with ForegroundServiceDidNotStartInTimeException.
            val startedNormal = runCatching {
                appContext.startService(intent) != null
            }.getOrDefault(false)
            if (!startedNormal) {
                serviceRunning = false
                if (!pendingStartForeground) {
                    runCatching {
                        ContextCompat.startForegroundService(appContext, intent)
                    }.onSuccess {
                        pendingStartForeground = true
                    }
                }
            }
        }

        private fun stopServiceSafe(appContext: Context) {
            if (pendingStartForeground && !serviceRunning) {
                // Do not call stopService() while a startForegroundService() promise is still unfulfilled
                // on Android 12–15; dispatch ACTION_STOP and let onStartCommand() satisfy the FGS contract
                // and observe !needAlive before stopping cleanly.
                val stopIntent = Intent(appContext, QlinkKeepAliveService::class.java).apply {
                    action = ACTION_STOP
                }
                runCatching {
                    appContext.startService(stopIntent)
                }
                return
            }
            if (!serviceRunning) {
                runCatching {
                    appContext.stopService(Intent(appContext, QlinkKeepAliveService::class.java))
                }
                return
            }
            serviceRunning = false
            runCatching {
                appContext.stopService(Intent(appContext, QlinkKeepAliveService::class.java))
            }
        }
    }
}
