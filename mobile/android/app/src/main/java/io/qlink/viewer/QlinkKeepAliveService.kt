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
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.os.SystemClock
import androidx.core.app.NotificationCompat
import androidx.core.app.ServiceCompat
import androidx.core.content.ContextCompat
import java.util.Locale
import java.util.concurrent.CopyOnWriteArraySet

enum class KeepAliveEvent {
    IMMEDIATE_DISCONNECT,
    GRACE_EXPIRED_SUSPEND,
}

fun interface KeepAliveEventListener {
    fun onEvent(event: KeepAliveEvent)
}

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

    val hasActiveFileTransfer: Boolean
        get() = isActive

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
 * and three-stage balanced background remote session keep-alive.
 * Starts only when needed, counts down during background grace period, defers during active
 * file transfers / PiP, and stops immediately when idle or grace expires (0 background drain).
 */
class QlinkKeepAliveService : Service() {

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onCreate() {
        super.onCreate()
        activeService = this
        ensureNotificationChannel()
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        activeService = this
        val action = intent?.action
        val liveNeedAlive: Boolean
        val liveSessionActive: Boolean
        val liveMicActive: Boolean
        val liveFileActive: Boolean
        val liveTargetName: String
        val liveFileLabel: String
        val liveInBackground: Boolean
        val liveInPip: Boolean
        val liveRemainingSec: Int
        val startedViaFgs: Boolean
        synchronized(stateLock) {
            startedViaFgs = pendingStartForeground
            pendingStartForeground = false
            liveSessionActive = curSessionActive
            liveMicActive = curMicActive
            liveFileActive = curFileActive
            liveTargetName = curTargetName
            liveFileLabel = curFileLabel
            liveInBackground = curInBackground
            liveInPip = curInPip
            liveRemainingSec = computeDisplayRemainingSecLocked()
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

        fun tryStartForegroundWithFallbacks(notif: Notification, primaryType: Int): Int? {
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
                        sessionActive = liveSessionActive,
                        micActive = false,
                        fileActive = liveFileActive,
                        targetName = targetName,
                        fileLabel = fileLabel,
                        inBackground = liveInBackground,
                        inPip = liveInPip,
                        remainingSec = liveRemainingSec,
                    )
                }
                val ok = runCatching {
                    ServiceCompat.startForeground(this, NOTIFICATION_ID, n, t)
                    true
                }.getOrDefault(false)
                if (ok) return t
            }
            return null
        }

        fun satisfyFgsContractBeforeStop() {
            if (!serviceRunning && startedViaFgs) {
                val placeholder = buildNotification(
                    sessionActive = false,
                    micActive = false,
                    fileActive = false,
                    targetName = targetName,
                    fileLabel = fileLabel,
                    inBackground = false,
                    inPip = false,
                    remainingSec = 0,
                )
                tryStartForegroundWithFallbacks(placeholder, fallbackFgsType)
            }
        }

        if (action == ACTION_IMMEDIATE_DISCONNECT) {
            val remainingFileActive: Boolean
            val remainingFileLabel: String
            synchronized(stateLock) {
                curSessionActive = false
                curMicActive = false
                curInBackground = false
                curInPip = false
                curBgCountdownDeadlineMs = 0L
                curPausedRemainingSec = 0
                curBgRemainingSec = 0
                curTargetName = ""
                // Only clear in-session remote file modal lease; preserve standalone Tab 2 file transfer lease.
                fileTransferTracker.update(source = FILE_SOURCE_MODAL, active = false)
                remainingFileActive = curFileActive
                remainingFileLabel = curFileLabel
            }
            mainHandler.removeCallbacks(countdownRunnable)
            // Defense-in-depth: clear 15m cold-launch pill keys directly in SharedPreferences
            // in case MainActivity is frozen/destroyed and `listeners` is empty.
            runCatching {
                applicationContext.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
                    .edit()
                    .remove(PREF_LAST_ACTIVE_DEVICE_ID)
                    .remove(PREF_LAST_ACTIVE_DEVICE_NAME)
                    .remove(PREF_LAST_ACTIVE_TIMESTAMP_MS)
                    .apply()
            }
            dispatchEvent(KeepAliveEvent.IMMEDIATE_DISCONNECT)
            if (remainingFileActive) {
                if (serviceRunning) {
                    refreshNotificationNow()
                } else {
                    val fileNotif = buildNotification(
                        sessionActive = false,
                        micActive = false,
                        fileActive = true,
                        targetName = "",
                        fileLabel = remainingFileLabel,
                        inBackground = false,
                        inPip = false,
                        remainingSec = 0,
                    )
                    val startedType = tryStartForegroundWithFallbacks(fileNotif, fallbackFgsType)
                    if (startedType == null) {
                        stopAndClear(startId)
                    } else {
                        val stillNeedAlive = synchronized(stateLock) {
                            val alive = curSessionActive || curMicActive || curFileActive
                            serviceRunning = alive
                            runningWithMicFgs = false
                            alive
                        }
                        if (!stillNeedAlive) {
                            stopAndClear(startId)
                        }
                    }
                }
            } else {
                satisfyFgsContractBeforeStop()
                stopAndClear(startId)
            }
            return START_NOT_STICKY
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
            sessionActive = sessionActive,
            micActive = effectiveMic,
            fileActive = fileActive,
            targetName = targetName,
            fileLabel = fileLabel,
            inBackground = liveInBackground,
            inPip = liveInPip,
            remainingSec = liveRemainingSec,
        )
        val fgsType = resolveKeepAliveForegroundServiceType(
            sdkInt = Build.VERSION.SDK_INT,
            micActive = micActive,
            micPermissionGranted = hasMicPermission,
        )

        val startedType = tryStartForegroundWithFallbacks(notification, fgsType)

        if (startedType == null) {
            stopAndClear(startId)
        } else {
            val stillNeedAlive = synchronized(stateLock) {
                val alive = curSessionActive || curMicActive || curFileActive
                serviceRunning = alive
                runningWithMicFgs = alive &&
                    Build.VERSION.SDK_INT >= Build.VERSION_CODES.R &&
                    startedType == ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE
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
            if (activeService === this) {
                activeService = null
            }
            serviceRunning = false
            runningWithMicFgs = false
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

    internal fun refreshNotificationNow() {
        val snapshot = synchronized(stateLock) {
            if (!serviceRunning) return
            val needAlive = curSessionActive || curMicActive || curFileActive
            if (!needAlive) return
            NotificationSnapshot(
                sessionActive = curSessionActive,
                micActive = curMicActive,
                fileActive = curFileActive,
                targetName = curTargetName,
                fileLabel = curFileLabel,
                inBackground = curInBackground,
                inPip = curInPip,
                remainingSec = computeDisplayRemainingSecLocked(),
            )
        }
        val hasMicPermission = ContextCompat.checkSelfPermission(
            this,
            Manifest.permission.RECORD_AUDIO,
        ) == PackageManager.PERMISSION_GRANTED
        val notif = buildNotification(
            sessionActive = snapshot.sessionActive,
            micActive = snapshot.micActive && hasMicPermission,
            fileActive = snapshot.fileActive,
            targetName = snapshot.targetName,
            fileLabel = snapshot.fileLabel,
            inBackground = snapshot.inBackground,
            inPip = snapshot.inPip,
            remainingSec = snapshot.remainingSec,
        )
        runCatching {
            val nm = getSystemService(Context.NOTIFICATION_SERVICE) as? NotificationManager
            nm?.notify(NOTIFICATION_ID, notif)
        }
    }

    internal fun stopAndClear(startId: Int? = null) {
        synchronized(stateLock) {
            serviceRunning = false
            runningWithMicFgs = false
            pendingStartForeground = false
        }
        runCatching {
            ServiceCompat.stopForeground(this, ServiceCompat.STOP_FOREGROUND_REMOVE)
        }
        runCatching {
            val nm = getSystemService(Context.NOTIFICATION_SERVICE) as? NotificationManager
            nm?.cancel(NOTIFICATION_ID)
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
        sessionActive: Boolean,
        micActive: Boolean,
        fileActive: Boolean,
        targetName: String,
        fileLabel: String,
        inBackground: Boolean,
        inPip: Boolean,
        remainingSec: Int,
    ): Notification {
        val launchIntent = Intent(this, MainActivity::class.java).apply {
            flags = Intent.FLAG_ACTIVITY_SINGLE_TOP
        }
        val contentIntent = PendingIntent.getActivity(
            this,
            0,
            launchIntent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )

        val title: String
        val text: String
        when {
            sessionActive && fileActive && inPip -> {
                title = "Qlink 后台保活（暂不休眠）"
                text = "文件传输与小窗运行中 · 已暂停休眠倒计时"
            }
            sessionActive && inBackground && fileActive -> {
                title = "Qlink 文件传输中"
                text = if (fileLabel.isNotEmpty()) {
                    "$fileLabel · 传输中暂不休眠"
                } else {
                    "文件传输进行中 · 已暂停休眠倒计时"
                }
            }
            sessionActive && inPip -> {
                title = "Qlink 小窗画中画运行中"
                text = if (targetName.isNotEmpty()) {
                    "「$targetName」小窗运行中 · 已暂停休眠倒计时"
                } else {
                    "画中画小窗运行中 · 已暂停休眠倒计时"
                }
            }
            sessionActive && inBackground -> {
                title = if (targetName.isNotEmpty()) "Qlink 后台保活 · $targetName" else "Qlink 远控后台保活"
                text = "远控后台保活中 · ${formatCountdownMmSs(remainingSec)} 后自动休眠省电"
            }
            micActive -> {
                title = "Qlink 远程语音传输中"
                text = if (targetName.isNotEmpty()) "正在向「$targetName」传输麦克风语音" else "正在进行远程语音传声"
            }
            fileActive -> {
                title = "Qlink 文件传输中"
                text = fileLabel.ifEmpty { "正在保持后台文件传输稳定运行" }
            }
            else -> {
                title = "Qlink 远控连接保活"
                text = if (targetName.isNotEmpty()) "已连接到「$targetName」，轻点返回远控画面" else "远程控制会话连接中，轻点返回应用"
            }
        }

        val builder = NotificationCompat.Builder(this, CHANNEL_ID)
            .setSmallIcon(R.drawable.ic_stat_qlink)
            .setContentTitle(title)
            .setContentText(text)
            .setOngoing(true)
            .setOnlyAlertOnce(true)
            .setSilent(true)
            .setCategory(NotificationCompat.CATEGORY_SERVICE)
            .setPriority(NotificationCompat.PRIORITY_LOW)
            .setContentIntent(contentIntent)

        if (sessionActive) {
            val disconnectIntent = Intent(this, QlinkKeepAliveService::class.java).apply {
                action = ACTION_IMMEDIATE_DISCONNECT
                setPackage(packageName)
            }
            val disconnectPendingIntent = PendingIntent.getService(
                this,
                REQ_CODE_IMMEDIATE_DISCONNECT,
                disconnectIntent,
                PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
            )
            builder.addAction(0, "立即断开", disconnectPendingIntent)
        }

        return builder.build()
    }

    private data class NotificationSnapshot(
        val sessionActive: Boolean,
        val micActive: Boolean,
        val fileActive: Boolean,
        val targetName: String,
        val fileLabel: String,
        val inBackground: Boolean,
        val inPip: Boolean,
        val remainingSec: Int,
    )

    companion object {
        const val CHANNEL_ID = "qlink_session_channel"
        const val CHANNEL_NAME = "Qlink 远控与语音保活"
        const val NOTIFICATION_ID = 38443
        const val FILE_SOURCE_DEFAULT = "default"
        const val FILE_SOURCE_SCREEN = "screen"
        const val FILE_SOURCE_MODAL = "modal"

        const val PREFS_NAME = "qlink_v2_prefs"
        private const val PREF_LAST_ACTIVE_DEVICE_ID = "qlink.last_active_session.device_id"
        private const val PREF_LAST_ACTIVE_DEVICE_NAME = "qlink.last_active_session.device_name"
        private const val PREF_LAST_ACTIVE_TIMESTAMP_MS = "qlink.last_active_session.timestamp_ms"
        const val PREF_BG_GRACE_SEC = "qlink.bg.grace_sec"
        const val DEFAULT_BG_GRACE_SEC = 180
        val VALID_BG_GRACE_OPTIONS_SEC = intArrayOf(30, 60, 180, 300)

        private const val ACTION_START_OR_UPDATE = "io.qlink.viewer.action.KEEP_ALIVE_UPDATE"
        private const val ACTION_STOP = "io.qlink.viewer.action.KEEP_ALIVE_STOP"
        private const val ACTION_IMMEDIATE_DISCONNECT = "io.qlink.viewer.action.KEEP_ALIVE_IMMEDIATE_DISCONNECT"
        private const val REQ_CODE_IMMEDIATE_DISCONNECT = 38444
        private const val EXTRA_MIC_ACTIVE = "extra_mic_active"
        private const val EXTRA_FILE_ACTIVE = "extra_file_active"
        private const val EXTRA_SESSION_ACTIVE = "extra_session_active"
        private const val EXTRA_TARGET_NAME = "extra_target_name"
        private const val EXTRA_FILE_LABEL = "extra_file_label"

        private val stateLock = Any()
        private val mainHandler = Handler(Looper.getMainLooper())
        private val listeners = CopyOnWriteArraySet<KeepAliveEventListener>()

        @Volatile
        private var activeService: QlinkKeepAliveService? = null
        @Volatile
        private var cachedAppContext: Context? = null
        @Volatile
        private var serviceRunning = false
        private var runningWithMicFgs = false
        private var pendingStartForeground = false
        private var curSessionActive = false
        private var curMicActive = false
        private val fileTransferTracker = KeepAliveFileTransferTracker()
        private var curTargetName = ""
        private var curInBackground = false
        private var curInPip = false
        private var curGraceSec = DEFAULT_BG_GRACE_SEC
        private var curBgCountdownDeadlineMs = 0L
        private var curPausedRemainingSec = 0
        private var curBgRemainingSec = 0

        private val curFileActive: Boolean
            get() = fileTransferTracker.isActive

        private val curFileLabel: String
            get() = fileTransferTracker.currentLabel

        val hasActiveFileTransfer: Boolean
            get() = synchronized(stateLock) { fileTransferTracker.hasActiveFileTransfer }

        private val countdownRunnable = object : Runnable {
            override fun run() {
                onCountdownTick()
            }
        }

        fun normalizeGraceSec(raw: Int): Int =
            if (VALID_BG_GRACE_OPTIONS_SEC.contains(raw)) raw else DEFAULT_BG_GRACE_SEC

        fun readBgGraceSec(context: Context): Int {
            val prefs = context.applicationContext.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
            return normalizeGraceSec(prefs.getInt(PREF_BG_GRACE_SEC, DEFAULT_BG_GRACE_SEC))
        }

        fun writeBgGraceSec(context: Context, seconds: Int): Int {
            val normalized = normalizeGraceSec(seconds)
            context.applicationContext.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
                .edit()
                .putInt(PREF_BG_GRACE_SEC, normalized)
                .apply()
            synchronized(stateLock) {
                curGraceSec = normalized
            }
            return normalized
        }

        fun formatGraceOptionLabel(seconds: Int): String = when (seconds) {
            30 -> "30秒"
            60 -> "1分钟"
            180 -> "3分钟(推荐)"
            300 -> "5分钟"
            else -> "${seconds}秒"
        }

        fun formatCountdownMmSs(remainingSec: Int): String {
            val clamped = remainingSec.coerceAtLeast(0)
            val m = clamped / 60
            val s = clamped % 60
            return String.format(Locale.US, "%d:%02d", m, s)
        }

        fun addEventListener(listener: KeepAliveEventListener) {
            listeners.add(listener)
        }

        fun removeEventListener(listener: KeepAliveEventListener) {
            listeners.remove(listener)
        }

        fun syncSessionState(
            context: Context,
            sessionActive: Boolean,
            micActive: Boolean,
            targetName: String = "",
        ) {
            val appCtx = context.applicationContext
            cachedAppContext = appCtx
            val refreshNow = synchronized(stateLock) {
                curSessionActive = sessionActive
                curMicActive = sessionActive && micActive
                if (targetName.isNotBlank()) curTargetName = targetName
                if (!sessionActive) {
                    curTargetName = ""
                    curInBackground = false
                    curInPip = false
                    curBgCountdownDeadlineMs = 0L
                    curPausedRemainingSec = 0
                    curBgRemainingSec = 0
                    mainHandler.removeCallbacks(countdownRunnable)
                }
                applyStateLocked(appCtx)
            }
            if (refreshNow) {
                activeService?.refreshNotificationNow()
            }
        }

        fun enterBackgroundGrace(
            context: Context,
            graceSec: Int = readBgGraceSec(context),
        ) {
            val appCtx = context.applicationContext
            cachedAppContext = appCtx
            val normalizedGrace = normalizeGraceSec(graceSec)
            var startTicker = false
            var refreshNow = false
            synchronized(stateLock) {
                if (!curSessionActive) return
                val alreadyTicking = curInBackground && curBgCountdownDeadlineMs > 0L && !curInPip && !curFileActive
                curInBackground = true
                curGraceSec = normalizedGrace
                if (curInPip || curFileActive) {
                    // Smart deferral: hold full grace period until PiP / file transfer finishes
                    if (curBgCountdownDeadlineMs > 0L) {
                        curPausedRemainingSec = computeRemainingSecFromDeadlineLocked().coerceAtLeast(1)
                    } else if (curPausedRemainingSec <= 0) {
                        curPausedRemainingSec = normalizedGrace
                    }
                    curBgRemainingSec = curPausedRemainingSec
                    curBgCountdownDeadlineMs = 0L
                    mainHandler.removeCallbacks(countdownRunnable)
                } else if (!alreadyTicking) {
                    val sec = if (curPausedRemainingSec > 0) curPausedRemainingSec else normalizedGrace
                    curPausedRemainingSec = 0
                    curBgRemainingSec = sec
                    curBgCountdownDeadlineMs = SystemClock.elapsedRealtime() + sec * 1000L
                    startTicker = true
                }
                refreshNow = if (serviceRunning && activeService != null) {
                    true
                } else {
                    applyStateLocked(appCtx)
                }
            }
            if (refreshNow) {
                activeService?.refreshNotificationNow()
            }
            if (startTicker) {
                mainHandler.removeCallbacks(countdownRunnable)
                mainHandler.postDelayed(countdownRunnable, 1000L)
            }
        }

        fun returnToForeground(context: Context) {
            val appCtx = context.applicationContext
            cachedAppContext = appCtx
            var refreshNow = false
            synchronized(stateLock) {
                curInBackground = false
                curBgCountdownDeadlineMs = 0L
                curPausedRemainingSec = 0
                curBgRemainingSec = 0
                mainHandler.removeCallbacks(countdownRunnable)
                if (curSessionActive && serviceRunning) {
                    refreshNow = true
                }
            }
            if (refreshNow) {
                activeService?.refreshNotificationNow()
            }
        }

        fun setPipActive(context: Context, inPip: Boolean) {
            val appCtx = context.applicationContext
            cachedAppContext = appCtx
            var startTicker = false
            var refreshNow = false
            synchronized(stateLock) {
                if (curInPip == inPip) return
                curInPip = inPip
                if (curSessionActive) {
                    if (curInBackground) {
                        if (inPip) {
                            if (curBgCountdownDeadlineMs > 0L) {
                                curPausedRemainingSec = computeRemainingSecFromDeadlineLocked().coerceAtLeast(1)
                                curBgRemainingSec = curPausedRemainingSec
                                curBgCountdownDeadlineMs = 0L
                            }
                            mainHandler.removeCallbacks(countdownRunnable)
                        } else if (!curFileActive && curBgCountdownDeadlineMs == 0L) {
                            val resumeSec = if (curPausedRemainingSec > 0) curPausedRemainingSec else curGraceSec
                            curPausedRemainingSec = 0
                            curBgRemainingSec = resumeSec
                            curBgCountdownDeadlineMs = SystemClock.elapsedRealtime() + resumeSec * 1000L
                            startTicker = true
                        }
                    }
                    refreshNow = serviceRunning
                }
            }
            if (refreshNow) {
                activeService?.refreshNotificationNow()
            }
            if (startTicker) {
                mainHandler.removeCallbacks(countdownRunnable)
                mainHandler.postDelayed(countdownRunnable, 1000L)
            }
        }

        fun setFileTransferActive(
            context: Context,
            active: Boolean,
            label: String = "",
            source: String = FILE_SOURCE_DEFAULT,
        ) {
            val appCtx = context.applicationContext
            cachedAppContext = appCtx
            var startTicker = false
            var refreshNow = false
            synchronized(stateLock) {
                fileTransferTracker.update(source = source, active = active, label = label)
                if (curSessionActive && curInBackground) {
                    if (curFileActive) {
                        if (curBgCountdownDeadlineMs > 0L) {
                            curPausedRemainingSec = computeRemainingSecFromDeadlineLocked().coerceAtLeast(1)
                            curBgRemainingSec = curPausedRemainingSec
                            curBgCountdownDeadlineMs = 0L
                        }
                        mainHandler.removeCallbacks(countdownRunnable)
                    } else if (!curInPip && curBgCountdownDeadlineMs == 0L) {
                        val resumeSec = if (curPausedRemainingSec > 0) curPausedRemainingSec else curGraceSec
                        curPausedRemainingSec = 0
                        curBgRemainingSec = resumeSec
                        curBgCountdownDeadlineMs = SystemClock.elapsedRealtime() + resumeSec * 1000L
                        startTicker = true
                    }
                    refreshNow = serviceRunning
                }
                if (applyStateLocked(appCtx)) {
                    refreshNow = true
                }
            }
            if (refreshNow) {
                activeService?.refreshNotificationNow()
            }
            if (startTicker) {
                mainHandler.removeCallbacks(countdownRunnable)
                mainHandler.postDelayed(countdownRunnable, 1000L)
            }
        }

        fun stopAll(context: Context) {
            val appCtx = context.applicationContext
            cachedAppContext = appCtx
            synchronized(stateLock) {
                curSessionActive = false
                curMicActive = false
                curInBackground = false
                curInPip = false
                curBgCountdownDeadlineMs = 0L
                curPausedRemainingSec = 0
                curBgRemainingSec = 0
                fileTransferTracker.clear()
                curTargetName = ""
                mainHandler.removeCallbacks(countdownRunnable)
                stopServiceSafe(appCtx)
            }
        }

        private fun computeRemainingSecFromDeadlineLocked(): Int {
            val deadline = curBgCountdownDeadlineMs
            if (deadline <= 0L) return 0
            val remMs = deadline - SystemClock.elapsedRealtime()
            return if (remMs <= 0L) 0 else ((remMs + 999L) / 1000L).toInt()
        }

        private fun computeDisplayRemainingSecLocked(): Int = when {
            curBgCountdownDeadlineMs > 0L -> computeRemainingSecFromDeadlineLocked()
            curPausedRemainingSec > 0 -> curPausedRemainingSec
            curBgRemainingSec > 0 -> curBgRemainingSec
            else -> curGraceSec
        }

        private fun onCountdownTick() {
            var expired = false
            var nextDelayMs = 0L
            var shouldRefreshNotif = false
            synchronized(stateLock) {
                if (!curSessionActive || !curInBackground || curInPip || curFileActive || curBgCountdownDeadlineMs <= 0L) {
                    return
                }
                val remainingMs = curBgCountdownDeadlineMs - SystemClock.elapsedRealtime()
                if (remainingMs <= 0L) {
                    expired = true
                    curSessionActive = false
                    curMicActive = false
                    curInBackground = false
                    curInPip = false
                    curBgCountdownDeadlineMs = 0L
                    curPausedRemainingSec = 0
                    curBgRemainingSec = 0
                    curTargetName = ""
                } else {
                    curBgRemainingSec = ((remainingMs + 999L) / 1000L).toInt().coerceAtLeast(1)
                    nextDelayMs = remainingMs.coerceAtMost(1000L)
                    shouldRefreshNotif = serviceRunning
                }
            }
            if (expired) {
                mainHandler.removeCallbacks(countdownRunnable)
                dispatchEvent(KeepAliveEvent.GRACE_EXPIRED_SUSPEND)
                // Keep FGS alive briefly (~350ms) so disconnect & lease-release packets flush before App Freezer.
                mainHandler.postDelayed({
                    val stillNeedAlive = synchronized(stateLock) {
                        curSessionActive || curMicActive || curFileActive
                    }
                    val svc = activeService
                    if (stillNeedAlive) {
                        svc?.refreshNotificationNow()
                    } else if (svc != null) {
                        svc.stopAndClear()
                    } else {
                        cachedAppContext?.let { ctx ->
                            synchronized(stateLock) { stopServiceSafe(ctx) }
                        }
                    }
                }, 350L)
            } else {
                if (shouldRefreshNotif) {
                    activeService?.refreshNotificationNow()
                }
                if (nextDelayMs > 0L) {
                    mainHandler.postDelayed(countdownRunnable, nextDelayMs)
                }
            }
        }

        private fun dispatchEvent(event: KeepAliveEvent) {
            mainHandler.post {
                for (listener in listeners) {
                    runCatching { listener.onEvent(event) }
                }
            }
        }

        /**
         * Reconciles service lifecycle with current keep-alive flags.
         * Returns true when the caller should invoke `activeService?.refreshNotificationNow()`
         * after releasing `stateLock` instead of restarting the service.
         */
        private fun applyStateLocked(appContext: Context): Boolean {
            val needAlive = curSessionActive || curMicActive || curFileActive
            if (!needAlive) {
                stopServiceSafe(appContext)
                return false
            }
            if (serviceRunning && activeService != null) {
                val desiredMicFgs = Build.VERSION.SDK_INT >= Build.VERSION_CODES.R &&
                    curMicActive &&
                    ContextCompat.checkSelfPermission(
                        appContext,
                        Manifest.permission.RECORD_AUDIO,
                    ) == PackageManager.PERMISSION_GRANTED
                val needFgsTypeChange = !curInBackground && (desiredMicFgs != runningWithMicFgs)
                if (!needFgsTypeChange) {
                    // Already running in foreground with compatible FGS type (or app is in background
                    // where Android 12–15 forbids startService/startForegroundService): refresh in place.
                    return true
                }
            }
            if (curInBackground && !serviceRunning) return false
            if (curInBackground) return activeService != null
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
                if (activeService != null) {
                    // Service is still alive; never clobber `serviceRunning` or retry illegal background FGS start.
                    return serviceRunning
                }
                serviceRunning = false
                runningWithMicFgs = false
                if (!pendingStartForeground) {
                    runCatching {
                        ContextCompat.startForegroundService(appContext, intent)
                    }.onSuccess {
                        pendingStartForeground = true
                    }
                }
            }
            return false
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
                runningWithMicFgs = false
                runCatching {
                    appContext.stopService(Intent(appContext, QlinkKeepAliveService::class.java))
                }
                return
            }
            serviceRunning = false
            runningWithMicFgs = false
            runCatching {
                appContext.stopService(Intent(appContext, QlinkKeepAliveService::class.java))
            }
        }
    }
}
