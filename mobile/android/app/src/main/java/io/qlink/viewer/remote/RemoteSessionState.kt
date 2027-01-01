package io.qlink.viewer.remote

import android.content.Context
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateListOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import io.qlink.viewer.QlinkNative
import io.qlink.viewer.SecureCredentialStore
import org.json.JSONArray
import org.json.JSONObject

enum class ControlInputMode { TOUCH, MOUSE_POINTER }
enum class ExternalMouseMode(val id: String, val label: String, val description: String) {
    AUTO_DESKTOP_ABSOLUTE("desktop_abs", "桌面绝对", "画布内隐藏系统光标，零偏移绝对对齐，本地渲染虚拟光标（推荐办公）"),
    GAME_RELATIVE_LOCKED("game_rel", "游戏锁定", "请求系统指针捕获并直通原始相对位移，适合 FPS / 3D 视角游戏"),
    DISABLED("disabled", "仅触控", "停用外接鼠标直通，仅使用屏幕触控与虚拟光标"),
}
enum class QualityPreset(val label: String, val subLabel: String, val bitrateKbps: Int, val isAuto: Boolean) {
    AUTO("自动", "智能", 14000, true),
    SMOOTH("流畅", "6M", 6000, false),
    HD("高清", "14M", 14000, false),
    UHD("超清", "24M", 24000, false),
    ORIGINAL("原画", "40M", 40000, false),
    ULTRA_4K("4K", "60M", 60000, false),
}
enum class PrivacyMode(val code: Int, val label: String) {
    OFF(0, "不启用"),
    MONITOR_OFF(1, "关闭显示屏"),
    PRIVACY_SCREEN(2, "隐私屏保"),
}
enum class PrivacyWallpaper(val id: String, val label: String, val accentHex: Long) {
    TECH_GRID("tech_grid", "科技网格", 0xFF38B2FF),
    PIXEL_CITY("pixel_city", "深夜像素", 0xFF5C8AE6),
    OLED_BLACK("oled_black", "OLED极简", 0xFF409CFF),
    CYBER_RAIN("cyber_rain", "霓虹雨夜", 0xFF28D4E8),
    CRT_GREEN("crt_green", "CRT终端", 0xFF2EE078),
    DEEP_SPACE("deep_space", "深空星环", 0xFF8494FF),
    RAINY_WINDOW("rainy_window", "雨夜窗景", 0xFF74A8D6),
    AURORA_FOREST("aurora_forest", "极光雪林", 0xFF36DAB2),
    RETRO_HANDHELD("retro_handheld", "复古掌机", 0xFFA4BC72),
    SYNTHWAVE("synthwave", "蒸汽波网", 0xFFD66CF0),
    INK_ZEN("ink_zen", "水墨禅意", 0xFF92A2B2),
    WARM_STUDY("warm_study", "暖光书房", 0xFFEEA852),
    CERAMIC_DAY("ceramic_day", "磨砂陶瓷", 0xFFD0D8E2),
    SOLID_BLACK("solid_black", "纯黑息屏", 0xFF1C1E24),
}
enum class AutoHideToolbarMode(val label: String) {
    NEVER("不隐藏"),
    FULLSCREEN("全屏隐藏"),
    ALWAYS("始终隐藏"),
}

data class FileTransferProgress(
    val direction: String, // "download" | "upload"
    val name: String,
    val remotePath: String,
    val localPath: String,
    val doneBytes: Long,
    val totalBytes: Long,
    val speedBps: Long,
    val resumedFrom: Long,
    val state: String, // "running" | "paused" | "done" | "error"
    val error: String? = null,
) {
    val fraction: Float
        get() = if (totalBytes > 0L) (doneBytes.toFloat() / totalBytes.toFloat()).coerceIn(0f, 1f) else 0f
}

data class RemoteDisplayItem(
    val index: Int,
    val deviceName: String,
    val friendlyName: String,
    val width: Int,
    val height: Int,
    val refreshHz: Int,
    val scalePct: Int,
    val isPrimary: Boolean,
    val isVirtual: Boolean,
    val nativeWidth: Int = 0,
    val nativeHeight: Int = 0,
    val supportedModes: List<String> = emptyList(),
)

data class ExtendedTelemetry(
    val routeName: String = "连接中",
    val routeCode: Int? = null,
    val isRelayOnly: Boolean = false,
    val rttMs: Float = 0f,
    val frameDelayMs: Float = 0f,
    val fps: Float = 0f,
    val submittedFps: Float = 0f,
    val renderedFps: Float? = null,
    val capP50Ms: Float = 0f,
    val encP50Ms: Float = 0f,
    val netFecP50Ms: Float = 0f,
    val decP50Ms: Float = 0f,
    val presentP50Ms: Float = 0f,
    val fecUnrecFrames: Int = 0,
    val kbps: Float = 0f,
    val lossPct: Float = 0f,
    val fecRecovered: Int = 0,
    val bytesRxTotal: Long = 0L,
    val connectedSecs: Long = 0L,
    val hostIp: String = "-",
    val clientIp: String = "-",
    val codecName: String = "-",
    val captureMode: String = "-",
    val encoderName: String = "",
    val activeWidth: Int = 0,
    val activeHeight: Int = 0,
    val activeFps: Int = 0,
    val resolutionLabel: String = "-",
    val networkTypeLabel: String = "-",
) {
    /** No transport/submission fallback: neither proves Android presented a frame. */
    val displayFps: Float?
        get() = renderedFps?.takeIf { it.isFinite() && it >= 0f }

    val displayFpsText: String
        get() = displayFps?.toInt()?.toString() ?: "--"

    /** Additive one-way pipeline latency segments (capture + encode + net/FEC + decode + present). */
    val additiveLatencyTotalMs: Float
        get() = capP50Ms + encP50Ms + netFecP50Ms + decP50Ms + presentP50Ms

    val estimatedFrameDelayText: String
        get() = effectiveFrameDelayMs.takeIf { it.isFinite() && it > 0.05f }
            ?.let { "≈${it.toInt()} ms" } ?: "-- ms"

    val hasLatencyBreakdown: Boolean
        get() = additiveLatencyTotalMs > 0.05f

    /** Frame latency matching the additive pipeline breakdown when segmented metrics are present. */
    val effectiveFrameDelayMs: Float
        get() = if (frameDelayMs > 0.05f) frameDelayMs else additiveLatencyTotalMs
}

data class ActivePortForward(
    val localPort: Int,
    val remoteHost: String,
    val remotePort: Int,
    val summary: String,
)

/**
 * Single source of truth for the active remote desktop session & persisted user preferences.
 * Dispatches real commands through QlinkNative to the Windows Host.
 */
class RemoteSessionController(
    context: Context,
    val nativeClient: QlinkNative,
) {
    private val prefs = context.getSharedPreferences("qlink_remote_ui_v2", Context.MODE_PRIVATE)
    private val secureCredStore = SecureCredentialStore.forSharedPreferences(prefs).apply {
        migrateAllLegacyUnlockPasswords()
    }
    private val deviceQualityPrefs = context.getSharedPreferences("qlink_device_quality_v1", Context.MODE_PRIVATE)
    private var activeQualityDeviceId: String? = null

    // Core UI visibility
    var showDrawer by mutableStateOf(false)
    @Volatile
    var lastVideoFrameAtMs: Long = 0L
    @Volatile var lastReceivedVideoCodec = -1
    internal val decoderCallbacks = io.qlink.viewer.DecoderCallbacks()
    internal val micCaptureGate = io.qlink.viewer.MicCaptureGate(nativeClient::setMicGeneration)
    internal var decoderTransport by mutableStateOf<io.qlink.viewer.DecoderTransport?>(null)
        private set
    internal fun bindDecoderTransport(stamp: io.qlink.viewer.DecoderTransport?) {
        micCaptureGate.bind(stamp)
        decoderCallbacks.transport(stamp)
        decoderTransport = stamp
    }
    var localLatchedSize: (() -> Pair<Int, Int>?)? = null
    private var hostOutput by mutableStateOf<io.qlink.viewer.HostOutputEvidence?>(null)
    var localTextureFps: (() -> Float?)? = null
    @Volatile
    var lastTelemetryAtMs: Long = 0L
    @Volatile var lastExtendedTelemetryElapsed: Long = -10_000L
    /** Monotonic elapsedRealtime lease during which external pickers/permissions must NOT trigger background auto-disconnect. */
    @Volatile
    var suppressBackgroundDisconnectUntilMs: Long = 0L
    var showKeyboard by mutableStateOf(false)
    var keyboardActiveTab by mutableIntStateOf(0)
    var keyboardLocalDialogOpen by mutableStateOf(false)
    var showKeymapEditor by mutableStateOf(false)
    var showFileTransferModal by mutableStateOf(false)
    var showTerminalModal by mutableStateOf(false)
    var showPortForwardModal by mutableStateOf(false)
    var showGuideOverlay by mutableStateOf(false)
    var guideStep by mutableIntStateOf(0)
    var isPipMode by mutableStateOf(false)
    var isLandscape by mutableStateOf(false)
    private var isExitingValue by mutableStateOf(false)
    var isExiting: Boolean
        get() = isExitingValue
        set(value) {
            if (value && value != isExitingValue) micCaptureGate.revoke()
            isExitingValue = value
        }
    var fullscreenWindowGuideActive by mutableStateOf(false)
    var inlineToast by mutableStateOf<String?>(null)

    // Top quick actions
    var soundEnabled by mutableStateOf(true)
    private var viewOnlyValue by mutableStateOf(false)
    var viewOnly: Boolean
        get() = viewOnlyValue
        set(value) {
            if (value && value != viewOnlyValue) micCaptureGate.revoke()
            viewOnlyValue = value
        }
    var annotateMode by mutableStateOf(false)
    var isAssistSession by mutableStateOf(false)

    // Input & Keymap toggles
    var keymapEnabled by mutableStateOf(prefs.getBoolean("keymap_enabled", false))
    var inputMode by mutableStateOf(
        if (prefs.getString("input_mode", "mouse") == "touch") ControlInputMode.TOUCH else ControlInputMode.MOUSE_POINTER
    )
    var showMouseButtons by mutableStateOf(prefs.getBoolean("show_mouse_buttons", true))
    var mouseButtonsOpacity by mutableFloatStateOf(prefs.getFloat("mouse_buttons_opacity", 0.78f).coerceIn(0.15f, 1.0f))
    var mouseButtonPosVersion by mutableIntStateOf(0)
    var mouseButtonsEditMode by mutableStateOf(false)
    var externalLeftButtonHeld by mutableStateOf(false)
    var externalMiddleButtonHeld by mutableStateOf(false)
    var externalRightButtonHeld by mutableStateOf(false)
    var precisionPointerMode by mutableStateOf(false)
    val canvasExtraTouchActive = mutableStateOf(false)
    var tabletTouchMode by mutableStateOf(prefs.getBoolean("tablet_touch_mode", false))
    var virtualMouseInTouch by mutableStateOf(prefs.getBoolean("virtual_mouse_in_touch", false))
    /** Direct-touch single-finger long-press behavior: false = left-button drag (default), true = right-click. */
    var touchLongPressRightClick by mutableStateOf(prefs.getBoolean("touch_long_press_right_click", false))

    // Quality settings (per-device persisted via qlink_device_quality_v1; default AUTO / 60fps / 100%)
    var targetFps by mutableIntStateOf(60)
    var customBitrateMode by mutableStateOf(false)
    var qualityPreset by mutableStateOf(QualityPreset.AUTO)
    var customBitrateKbps by mutableIntStateOf(8000)
    var forceRelayBoost by mutableStateOf(false)
    var allowPureRelay by mutableStateOf(false)
    var allowCfRelay by mutableStateOf(false)

    // Screen settings
    val displays = mutableStateListOf<RemoteDisplayItem>()
    var activeDisplayIndex by mutableIntStateOf(0)
    var selectedResolution by mutableStateOf("FOLLOW_HOST")
    var selectedScalePct by mutableIntStateOf(100)
    var quickSwitchScreenInTopBar by mutableStateOf(prefs.getBoolean("quick_switch_screen", false))
    var adaptiveNotchAvoidance by mutableStateOf(prefs.getBoolean("adaptive_notch", true))
    var superResLoadingLabel by mutableStateOf<String?>(null)
    var superResPendingAction by mutableStateOf<String?>(null)

    // One-click Remote Host Update state (pure-black progress overlay + auto-reconnect)
    private var currentHostSession: io.qlink.viewer.SessionStamp? = null
    private var updateFrom: io.qlink.viewer.SessionStamp? = null
    private var previousHostVersion: String = ""
    private var expectedUpdateVersion by mutableStateOf<String?>(null)
    private var returnedHost by mutableStateOf<io.qlink.viewer.HostVersionReceipt?>(null)
    val hostUpdateVersionConfirmed: Boolean
        get() = io.qlink.viewer.UpdateEvidence.verified(updateFrom, expectedUpdateVersion, returnedHost) &&
            (previousHostVersion.isEmpty() ||
                io.qlink.viewer.UpdateEvidence.version(returnedHost?.version) !=
                io.qlink.viewer.UpdateEvidence.version(previousHostVersion))
    var hostUpdateActive by mutableStateOf(false)
    var hostUpdateStatusText by mutableStateOf("")
    var hostUpdateProgress by mutableFloatStateOf(0f)
    var hostUpdateStageIndex by mutableIntStateOf(0)
    var hostUpdateFailed by mutableStateOf(false)
    var hostUpdateAwaitingReconnect by mutableStateOf(false)
    var hostUpdateSawDisconnect by mutableStateOf(false)

    // Peripherals
    var micQuickBarVisible by mutableStateOf(prefs.getBoolean("mic_quick_bar", false))
    private var micActiveValue by mutableStateOf(false)
    var micActive: Boolean
        get() = micActiveValue
        set(value) {
            if (!value && value != micActiveValue) micCaptureGate.revoke()
            micActiveValue = value
        }
    var connectedGamepadCount by mutableIntStateOf(0)
    var connectedKeyboardName by mutableStateOf("无")
    var connectedMouseName by mutableStateOf("无")
    var externalMouseMode by mutableStateOf(
        ExternalMouseMode.entries.firstOrNull {
            it.id == (prefs.getString("external_mouse_mode", "desktop_abs") ?: "desktop_abs")
        } ?: ExternalMouseMode.AUTO_DESKTOP_ABSOLUTE,
    )
    var externalKeyboardEnabled by mutableStateOf(prefs.getBoolean("external_keyboard_enabled", true))
    var externalMousePointerActive by mutableStateOf(false)
    var externalMousePointerCaptured by mutableStateOf(false)
    var gamepadDriverReady by mutableStateOf(false)

    // Security settings (auto-unlock persisted per target device with legacy global fallback)
    var hostSessionLocked by mutableStateOf(false)
    var captureBlockedReason by mutableStateOf("")
    var hostRunningAsSystem by mutableStateOf(false)
    var hostAppVersion by mutableStateOf("")
    var lastUpdateResult by mutableStateOf("")
    var autoUnlockEnabled by mutableStateOf(prefs.getBoolean("auto_unlock_enabled", false))
    var autoUnlockPassword by mutableStateOf(secureCredStore.loadUnlockPassword(null))
    var lockOnDisconnect by mutableStateOf(prefs.getBoolean("lock_on_disconnect", false))
    var hostMuted by mutableStateOf(prefs.getBoolean("host_muted", false))
    var restoreHostSoundOnExit by mutableStateOf(prefs.getBoolean("restore_host_sound", true))
    var privacyMode by mutableStateOf(
        PrivacyMode.entries.firstOrNull { it.code == prefs.getInt("privacy_mode", 0) } ?: PrivacyMode.OFF
    )
    var privacyWallpaper by mutableStateOf(
        PrivacyWallpaper.entries.firstOrNull {
            it.id == (prefs.getString("privacy_wallpaper", "tech_grid") ?: "tech_grid")
        } ?: PrivacyWallpaper.TECH_GRID
    )
    var clipboardSyncEnabled by mutableStateOf(prefs.getBoolean("clipboard_sync", true))

    // More settings
    var showDesktopNetworkHud by mutableStateOf(prefs.getBoolean("show_hud", true))
    var autoHideToolbar by mutableStateOf(
        AutoHideToolbarMode.entries.getOrElse(prefs.getInt("auto_hide_toolbar", 1)) { AutoHideToolbarMode.FULLSCREEN }
    )
    var smartMouseEnabled by mutableStateOf(prefs.getBoolean("smart_mouse", true))
    var pointerSpeed by mutableFloatStateOf(prefs.getFloat("pointer_speed", 1.0f))
    var toolbarCollapsed by mutableStateOf(autoHideToolbar == AutoHideToolbarMode.ALWAYS)

    // Assist auth challenge state
    private val assistFence = io.qlink.viewer.AssistPromptFence()
    internal var assistTicket by mutableStateOf<io.qlink.viewer.AssistTicket?>(null)
        private set
    internal var assistSubmitting by mutableStateOf(false)
        private set
    internal fun clearAssistPrompt() {
        assistFence.clear()
        assistTicket = null
        assistSubmitting = false
        authChallengeRequired = false
    }
    internal fun submitAssistPrompt(ticket: io.qlink.viewer.AssistTicket?, code: String): Boolean {
        if (ticket == null || !assistFence.current(ticket) || assistSubmitting || code.isBlank()) return false
        when (nativeClient.submitAssistCode(code, ticket)) {
            0 -> { assistSubmitting = true; authRejectedMessage = null; return true }
            1 -> {
                clearAssistPrompt()
                authChallengeRequired = true
                authRejectedMessage = "验证码请求已过期，请重新连接"
            }
            else -> authRejectedMessage = "未能发送验证码，请重试"
        }
        return false
    }
    private var authChallengeRequiredValue by mutableStateOf(false)
    var authChallengeRequired: Boolean
        get() = authChallengeRequiredValue
        set(value) {
            if (value && value != authChallengeRequiredValue) micCaptureGate.revoke()
            authChallengeRequiredValue = value
        }
    var authRejectedMessage by mutableStateOf<String?>(null)
    // Compact top-center control request capsule ("C 想控制此设备")
    var controlNudgeBanner by mutableStateOf<String?>(null)

    // Keymap appearance & haptics
    var keymapOpacity by mutableFloatStateOf(prefs.getFloat("km_opacity", 0.78f).coerceIn(0.15f, 1.0f))
    var keymapScale by mutableFloatStateOf(prefs.getFloat("km_scale", 1.0f))
    var cameraSensitivity by mutableFloatStateOf(prefs.getFloat("km_cam_sens", 1.0f))
    var pinchZoomEnabled by mutableStateOf(prefs.getBoolean("km_pinch_zoom", true))
    var keyClickHaptic by mutableStateOf(prefs.getBoolean("km_click_haptic", true))
    var gamepadRumbleHaptic by mutableStateOf(prefs.getBoolean("km_rumble_haptic", true))

    // Telemetry & live tools
    var telemetry by mutableStateOf(ExtendedTelemetry())
    var cursorShapeId by mutableIntStateOf(0)
    var remoteCursorVisible by mutableStateOf(true)
    var lastFrameCursorOmitted by mutableStateOf(false)
    var supportsCursorOmittedFlag by mutableStateOf(false)
    var ptyOutput by mutableStateOf("")
    var connectionFailed by mutableStateOf(false)
    var ptyConnected by mutableStateOf(false)
    var ptyError by mutableStateOf<String?>(null)
    var ptyEnded by mutableStateOf(false)
    private val ptyGate = io.qlink.viewer.PtyEventGate()
    private val sessionEvents = io.qlink.viewer.SessionEventFence()

    fun beginPtyEvents(): Long {
        val ticket = ptyGate.begin()
        ptyEnded = false
        ptyConnected = false
        ptyError = null
        ptyOutput = ""
        return ticket
    }

    fun currentPtyTicket(ticket: Long) = ptyGate.current(ticket)
    fun ptyCommandsReady(ticket: Long) = ptyGate.canSend(ticket, ptyConnected)

    fun endPtyEvents(ticket: Long) {
        val fence = ptyGate.retire(ticket) ?: return
        ptyConnected = false
        nativeClient.ptyClose(fence)
    }
    var activeFileTransfer by mutableStateOf<FileTransferProgress?>(null)
    val portForwards = mutableStateListOf<ActivePortForward>()
    internal val toolAccount = io.qlink.viewer.ToolAccountFence()
    internal var transferAccountKey: String = "guest:" + java.util.UUID.randomUUID().toString()
        private set
    internal fun bindToolAccount(userId: String?) {
        transferAccountKey = userId?.takeIf { it.isNotBlank() }?.let { "account:$it" } ?: "guest:" + java.util.UUID.randomUUID()
    }
    internal fun clearAccountTools() {
        ptyGate.close(); ptyOutput = ""; ptyConnected = false; ptyEnded = false; ptyError = null
        portForwards.clear(); activeFileTransfer = null
        lastSyncedClipboard = ""
        clearAssistPrompt()
    }

    var lastSyncedClipboard by mutableStateOf("")

    // Effective bitrate & estimated MB/min matching video formula
    val effectiveBitrateKbps: Int
        get() = if (customBitrateMode) customBitrateKbps else qualityPreset.bitrateKbps

    val estimatedMbPerMin: Int
        get() = ((effectiveBitrateKbps.toDouble() * 60.0) / 8000.0 * 0.95).toInt().coerceAtLeast(8)

    val formattedEstimatedUsage: String
        get() {
            val mbPerMin = estimatedMbPerMin.toDouble()
            val mbPerHour = mbPerMin * 60.0
            val minText = if (mbPerMin >= 1024.0) String.format("%.2f GB/分", mbPerMin / 1024.0) else String.format("%.0f MB/分", mbPerMin)
            val hourText = if (mbPerHour >= 1024.0) String.format("%.2f GB/时", mbPerHour / 1024.0) else String.format("%.0f MB/时", mbPerHour)
            return if (!customBitrateMode && qualityPreset.isAuto) {
                "按网络动态调节（约 $minText · $hourText）"
            } else {
                "$minText（约 $hourText）"
            }
        }

    val privacyAttentionNeeded: Boolean
        get() = privacyMode == PrivacyMode.OFF && !lockOnDisconnect

    val formattedSessionDataMb: String
        get() = formatTrafficBytes(telemetry.bytesRxTotal)

    companion object {
        fun formatTrafficBytes(bytes: Long): String {
            val safe = bytes.coerceAtLeast(0L)
            val b = safe.toDouble()
            val kb = 1024.0
            val mb = kb * 1024.0
            val gb = mb * 1024.0
            val tb = gb * 1024.0
            return when {
                b < kb -> "$safe B"
                b < mb -> String.format("%.1f KB", b / kb)
                b < gb -> String.format("%.2f MB", b / mb)
                b < tb -> String.format("%.2f GB", b / gb)
                else -> String.format("%.2f TB", b / tb)
            }
        }
    }

    val formattedDuration: String
        get() {
            val s = telemetry.connectedSecs
            val h = s / 3600
            val m = (s % 3600) / 60
            val sec = s % 60
            return String.format("%02d:%02d:%02d", h, m, sec)
        }

    fun reloadPrefsFromStorage() {
        clipboardSyncEnabled = prefs.getBoolean("clipboard_sync", true)
        showDesktopNetworkHud = prefs.getBoolean("show_hud", true)
        showMouseButtons = prefs.getBoolean("show_mouse_buttons", true)
        mouseButtonsOpacity = prefs.getFloat("mouse_buttons_opacity", 0.78f).coerceIn(0.15f, 1.0f)
        keymapOpacity = prefs.getFloat("km_opacity", 0.78f).coerceIn(0.15f, 1.0f)
        touchLongPressRightClick = prefs.getBoolean("touch_long_press_right_click", false)
    }

    fun resetHostSessionMetadata() {
        inputHandoffState = null
        returnedHost = null
        currentHostSession = null
        hostOutput = null
        hostSessionLocked = false
        captureBlockedReason = ""
        lastFrameCursorOmitted = false
        supportsCursorOmittedFlag = false
        hostRunningAsSystem = false
        hostAppVersion = ""
        lastUpdateResult = ""
    }

    /**
     * Silently loads per-device quality & auto-unlock memory (completely isolated per targetDeviceId;
     * unseen devices cleanly default to AUTO / 60fps / 100%, with legacy global auto-unlock fallback on first load).
     */
    fun loadDeviceQuality(targetDeviceId: String) {
        val cleanId = targetDeviceId.trim()
        if (activeQualityDeviceId != cleanId && hostUpdateActive) dismissRemoteHostUpdate()
        activeQualityDeviceId = cleanId.takeIf { it.isNotEmpty() }
        resetHostSessionMetadata()
        if (cleanId.isEmpty()) {
            qualityPreset = QualityPreset.AUTO
            targetFps = 60
            customBitrateMode = false
            customBitrateKbps = 8000
            selectedScalePct = 100
            autoUnlockEnabled = prefs.getBoolean("auto_unlock_enabled", false)
            autoUnlockPassword = secureCredStore.loadUnlockPassword(null)
            return
        }
        val prefix = "${cleanId}_"
        qualityPreset = QualityPreset.entries.getOrElse(
            deviceQualityPrefs.getInt("${prefix}quality_preset", QualityPreset.AUTO.ordinal),
        ) { QualityPreset.AUTO }
        targetFps = deviceQualityPrefs.getInt("${prefix}target_fps", 60)
        customBitrateMode = deviceQualityPrefs.getBoolean("${prefix}custom_bitrate_mode", false)
        customBitrateKbps = deviceQualityPrefs.getInt("${prefix}custom_bitrate_kbps", 8000).coerceIn(2000, 60_000)
        selectedScalePct = deviceQualityPrefs.getInt("${prefix}screen_scale_pct", 100).coerceIn(50, 100)

        val enabledKey = "auto_unlock_enabled_$cleanId"
        autoUnlockEnabled = if (prefs.contains(enabledKey)) {
            prefs.getBoolean(enabledKey, false)
        } else {
            prefs.getBoolean("auto_unlock_enabled", false)
        }
        autoUnlockPassword = secureCredStore.loadUnlockPassword(cleanId)
    }

    /**
     * Silently saves per-device quality memory for the active target device.
     */
    fun saveDeviceQuality(targetDeviceId: String? = activeQualityDeviceId) {
        val cleanId = targetDeviceId?.trim().orEmpty()
        if (cleanId.isEmpty()) return
        val prefix = "${cleanId}_"
        deviceQualityPrefs.edit()
            .putInt("${prefix}quality_preset", qualityPreset.ordinal)
            .putInt("${prefix}target_fps", targetFps)
            .putBoolean("${prefix}custom_bitrate_mode", customBitrateMode)
            .putInt("${prefix}custom_bitrate_kbps", customBitrateKbps.coerceIn(2000, 60_000))
            .putInt("${prefix}screen_scale_pct", selectedScalePct.coerceIn(50, 100))
            .apply()
    }

    fun getMouseButtonNormPos(controlId: String, landscape: Boolean): Pair<Float, Float>? {
        val orient = if (landscape) "l" else "p"
        val kx = "android_mouse_pos_v3_${orient}_${controlId}_x"
        val ky = "android_mouse_pos_v3_${orient}_${controlId}_y"
        if (!prefs.contains(kx) || !prefs.contains(ky)) return null
        return prefs.getFloat(kx, 0.5f).coerceIn(0f, 1f) to prefs.getFloat(ky, 0.5f).coerceIn(0f, 1f)
    }

    fun setMouseButtonNormPos(controlId: String, landscape: Boolean, normX: Float, normY: Float) {
        val orient = if (landscape) "l" else "p"
        prefs.edit()
            .putFloat("android_mouse_pos_v3_${orient}_${controlId}_x", normX.coerceIn(0f, 1f))
            .putFloat("android_mouse_pos_v3_${orient}_${controlId}_y", normY.coerceIn(0f, 1f))
            .apply()
        mouseButtonPosVersion += 1
    }

    fun resetMouseButtonPositions() {
        val ed = prefs.edit()
        for (orient in listOf("p", "l")) {
            for (ctrl in listOf("left", "right", "middle", "scroll")) {
                ed.remove("android_mouse_pos_v3_${orient}_${ctrl}_x")
                ed.remove("android_mouse_pos_v3_${orient}_${ctrl}_y")
                ed.remove("mouse_pos_${orient}_${ctrl}_x")
                ed.remove("mouse_pos_${orient}_${ctrl}_y")
            }
        }
        ed.apply()
        mouseButtonPosVersion += 1
    }

    fun persist() {
        val ed = prefs.edit()
            .putBoolean("keymap_enabled", keymapEnabled)
            .putString("input_mode", if (inputMode == ControlInputMode.TOUCH) "touch" else "mouse")
            .putBoolean("show_mouse_buttons", showMouseButtons)
            .putFloat("mouse_buttons_opacity", mouseButtonsOpacity.coerceIn(0.15f, 1.0f))
            .putBoolean("tablet_touch_mode", tabletTouchMode)
            .putBoolean("virtual_mouse_in_touch", virtualMouseInTouch)
            .putBoolean("touch_long_press_right_click", touchLongPressRightClick)
            .remove("quality_intent")
            .remove("true_color_444")
            .putBoolean("quick_switch_screen", quickSwitchScreenInTopBar)
            .putBoolean("adaptive_notch", adaptiveNotchAvoidance)
            .putBoolean("mic_quick_bar", micQuickBarVisible)
            .putString("external_mouse_mode", externalMouseMode.id)
            .putBoolean("external_keyboard_enabled", externalKeyboardEnabled)
            .putBoolean("lock_on_disconnect", lockOnDisconnect)
            .putBoolean("host_muted", hostMuted)
            .putBoolean("restore_host_sound", restoreHostSoundOnExit)
            .putInt("privacy_mode", privacyMode.code)
            .putString("privacy_wallpaper", privacyWallpaper.id)
            .putBoolean("clipboard_sync", clipboardSyncEnabled)
            .putBoolean("show_hud", showDesktopNetworkHud)
            .putInt("auto_hide_toolbar", autoHideToolbar.ordinal)
            .putBoolean("smart_mouse", smartMouseEnabled)
            .putFloat("pointer_speed", pointerSpeed)
            .putFloat("km_opacity", keymapOpacity.coerceIn(0.15f, 1.0f))
            .putFloat("km_scale", keymapScale)
            .putFloat("km_cam_sens", cameraSensitivity)
            .putBoolean("km_pinch_zoom", pinchZoomEnabled)
            .putBoolean("km_click_haptic", keyClickHaptic)
            .putBoolean("km_rumble_haptic", gamepadRumbleHaptic)
        val devId = activeQualityDeviceId?.trim().orEmpty()
        if (devId.isNotEmpty()) {
            ed.putBoolean("auto_unlock_enabled_$devId", autoUnlockEnabled)
                .remove(SecureCredentialStore.deviceLegacyKey(devId))
        } else {
            ed.putBoolean("auto_unlock_enabled", autoUnlockEnabled)
                .remove(SecureCredentialStore.LEGACY_GLOBAL_KEY)
        }
        ed.apply()
        val credSaved = secureCredStore.saveUnlockPassword(devId.takeIf { it.isNotEmpty() }, autoUnlockPassword)
        if (!credSaved && autoUnlockPassword.isNotEmpty()) {
            runCatching {
                android.util.Log.w(
                    "RemoteSessionState",
                    "Failed to encrypt auto-unlock password for device=${devId.ifEmpty { "global" }}",
                )
            }
            inlineToast = "自动解锁密码加密保存失败，请重新输入并保存"
        }
    }

    fun pushQualityToHost() {
        val isAuto = !customBitrateMode && qualityPreset.isAuto
        val br = effectiveBitrateKbps.coerceIn(2000, 60_000)
        persist()
        saveDeviceQuality()
        // Smooth preset downscales capture to 75% (respecting any stricter manual <75% override),
        // while HD+ / custom bitrate presets use the user's selectedScalePct (100% by default).
        val hostScale = if (!customBitrateMode && qualityPreset == QualityPreset.SMOOTH) {
            minOf(selectedScalePct, 75).coerceIn(50, 100)
        } else {
            selectedScalePct.coerceIn(50, 100)
        }
        // Mobile MediaCodec hardware decoders are 4:2:0 (qlink-mobile-ffi reports hevc_444_decode=false).
        val want444 = false
        // Send ONLY ONE atomic `QualityIntent` (mode=0 Auto; carries bitrate/FPS/scale cleanly).
        nativeClient.setQualityIntent(
            mode = 0,
            manualBitrateKbps = if (isAuto) 0 else br,
            maxFps = targetFps,
            manualScalePct = hostScale,
            allow444 = want444,
        )
    }

    fun applyPrivacyMode(mode: PrivacyMode) {
        privacyMode = mode
        persist()
        when (mode) {
            PrivacyMode.OFF -> {
                nativeClient.sendHostCommand(QlinkNative.HOST_ACTION_PRIVACY_SCREEN, false, "")
                nativeClient.sendHostCommand(QlinkNative.HOST_ACTION_TURN_OFF_MONITOR, false, "")
            }
            PrivacyMode.MONITOR_OFF -> {
                nativeClient.sendHostCommand(QlinkNative.HOST_ACTION_TURN_OFF_MONITOR, true, "")
            }
            PrivacyMode.PRIVACY_SCREEN -> {
                nativeClient.sendHostCommand(QlinkNative.HOST_ACTION_PRIVACY_SCREEN, true, privacyWallpaper.id)
            }
        }
    }

    fun applyPrivacyWallpaper(wp: PrivacyWallpaper) {
        privacyWallpaper = wp
        privacyMode = PrivacyMode.PRIVACY_SCREEN
        persist()
        nativeClient.sendHostCommand(QlinkNative.HOST_ACTION_PRIVACY_SCREEN, true, wp.id)
    }

    fun applyHostMute(muted: Boolean) {
        hostMuted = muted
        persist()
        nativeClient.sendHostCommand(QlinkNative.HOST_ACTION_MUTE_HOST, muted, "")
    }

    fun applyRestoreMuteOnExit(restore: Boolean) {
        restoreHostSoundOnExit = restore
        persist()
        nativeClient.sendHostCommand(QlinkNative.HOST_ACTION_RESTORE_MUTE_EXIT, restore, "")
    }

    fun applyLockOnDisconnect(lock: Boolean) {
        lockOnDisconnect = lock
        persist()
        nativeClient.sendHostCommand(QlinkNative.HOST_ACTION_LOCK_ON_EXIT, lock, "")
    }

    fun switchDisplay(index: Int) {
        activeDisplayIndex = index
        nativeClient.sendHostCommand(QlinkNative.HOST_ACTION_SWITCH_DISPLAY, true, index.toString())
    }

    fun cycleNextDisplay() {
        if (displays.size <= 1) {
            inlineToast = "当前主机仅有 1 个显示器"
            return
        }
        val nextItem = resolveNextDisplayItem(displays, activeDisplayIndex) ?: return
        switchDisplay(nextItem.index)
        inlineToast = "已切换至 ${nextItem.friendlyName.ifBlank { "显示器 ${nextItem.index + 1}" }}"
    }

    fun isSuperResConfirmedActive() = hostOutput?.tier(localLatchedSize?.invoke()) != null

    fun activeSuperResTierLabel(): String? =
        hostOutput?.tier(localLatchedSize?.invoke())?.uppercase(java.util.Locale.ROOT)

    fun requestSuperRes(mode: String) {
        val arg = when (mode) {
            "4k" -> {
                selectedResolution = "3840x2160"
                superResLoadingLabel = "正在开启 4K 超分..."
                "sr:4k"
            }
            "2k" -> {
                selectedResolution = "2560x1440"
                superResLoadingLabel = "正在开启 2K 超分..."
                "sr:2k"
            }
            else -> {
                selectedResolution = "FOLLOW_HOST"
                superResLoadingLabel = "正在还原原生分辨率..."
                "sr:off"
            }
        }
        hostOutput = null
        superResPendingAction = mode
        nativeClient.sendHostCommand(QlinkNative.HOST_ACTION_SET_RESOLUTION, true, arg)
    }

    fun startRemoteHostUpdate() {
        updateFrom = currentHostSession
        previousHostVersion = io.qlink.viewer.UpdateEvidence.version(hostAppVersion).orEmpty()
        expectedUpdateVersion = null
        returnedHost = null
        hostUpdateActive = true
        hostUpdateFailed = false
        hostUpdateAwaitingReconnect = false
        hostUpdateSawDisconnect = false
        hostUpdateStageIndex = 0
        hostUpdateProgress = 0.04f
        hostUpdateStatusText = "正在向被控端请求更新..."
        nativeClient.sendHostCommand(QlinkNative.HOST_ACTION_UPDATE_HOST, true, "")
    }

    fun dismissRemoteHostUpdate() {
        updateFrom = null
        previousHostVersion = ""
        expectedUpdateVersion = null
        hostUpdateActive = false
        hostUpdateFailed = false
        hostUpdateAwaitingReconnect = false
        hostUpdateSawDisconnect = false
        hostUpdateStatusText = ""
        hostUpdateProgress = 0f
        hostUpdateStageIndex = 0
    }

    private var inputHandoffState: String? = null
    fun handleHostStatusMessage(msg: String) {
        val handoff = when (msg) {
            "input_handoff_pending" -> "正在切换控制，请稍后重试"
            "input_release_pending" -> "正在释放按键，请稍后重试"
            "input_handoff_resolved" -> "上一会话输入释放完成"
            else -> null
        }
        if (handoff != null) {
            if (inputHandoffState != msg) { inputHandoffState = msg; inlineToast = handoff }
            return
        }
        if (msg.startsWith("sr_progress:")) {
            val body = msg.removePrefix("sr_progress:")
            // Even a legacy "ready" is only a control acknowledgement. Only a new
            // host status plus a matching local decoder presentation can finish this action.
            if (superResPendingAction == null) return
            superResLoadingLabel = when {
                body.startsWith("creating") -> "正在启动虚拟超级屏..."
                body.startsWith("switching") -> "正在切换超分分辨率..."
                body.startsWith("restoring") -> "正在还原原生分辨率..."
                body.startsWith("encoding") -> "正在同步高清画面..."
                else -> superResLoadingLabel
            }
            return
        }
        if (msg.startsWith("unlock_failed:")) {
            val reason = msg.removePrefix("unlock_failed:").trim()
            inlineToast = formatUnlockFailedMessage(reason)
            return
        }
        if (msg.startsWith("resolution_error:")) {
            val reason = msg.removePrefix("resolution_error:").trim()
            superResPendingAction = null
            superResLoadingLabel = null
            inlineToast = reason.ifBlank { "分辨率切换失败" }
            return
        }
        if (msg.startsWith("host_update:")) {
            if (!hostUpdateActive || isExiting) return
            val parts = msg.split(":", limit = 4)
            val phase = parts.getOrNull(1).orEmpty()
            val pct = io.qlink.viewer.UpdateEvidence.progress(parts.getOrNull(2)) ?: return
            val detail = parts.getOrNull(3).orEmpty()
            if (phase == "installing" || phase == "restarting") {
                io.qlink.viewer.UpdateEvidence.version(detail)?.let { expectedUpdateVersion = it }
            }
            when (phase) {
                "checking" -> {
                    hostUpdateActive = true
                    hostUpdateFailed = false
                    hostUpdateStageIndex = 0
                    hostUpdateProgress = 0.08f
                    hostUpdateStatusText = "正在检查最新版本..."
                }
                "up_to_date" -> {
                    dismissRemoteHostUpdate()
                    inlineToast = if (detail.isBlank()) "被控端已是最新版本" else "被控端已是最新版本 v$detail"
                }
                "downloading" -> {
                    hostUpdateActive = true
                    hostUpdateFailed = false
                    hostUpdateStageIndex = 1
                    hostUpdateProgress = (pct / 100f).coerceIn(0.08f, 0.90f)
                    val pctInt = pct.toInt().coerceIn(0, 100)
                    hostUpdateStatusText = if (detail.isBlank()) "正在下载更新包 ($pctInt%)" else "正在下载 v$detail ($pctInt%)"
                }
                "verifying" -> {
                    hostUpdateActive = true
                    hostUpdateFailed = false
                    hostUpdateStageIndex = 2
                    hostUpdateProgress = 0.92f
                    hostUpdateStatusText = "正在校验安装包..."
                }
                "installing" -> {
                    hostUpdateActive = true
                    hostUpdateFailed = false
                    hostUpdateStageIndex = 3
                    hostUpdateProgress = 0.95f
                    hostUpdateAwaitingReconnect = true
                    hostUpdateStatusText = if (detail.isBlank()) "正在安装更新..." else "正在安装 v$detail..."
                }
                "restarting" -> {
                    hostUpdateActive = true
                    hostUpdateFailed = false
                    hostUpdateStageIndex = 4
                    hostUpdateProgress = 0.98f
                    hostUpdateAwaitingReconnect = true
                    hostUpdateStatusText = "被控端重启中，完成后自动恢复连接..."
                }
                "error" -> {
                    hostUpdateActive = true
                    hostUpdateFailed = true
                    hostUpdateAwaitingReconnect = false
                    hostUpdateStatusText = if (detail.isBlank()) "更新失败，请稍后重试" else "更新失败：$detail"
                }
            }
        }
    }

    fun reconcileSuperResConfirmation() {
        val pending = superResPendingAction ?: return
        val output = hostOutput ?: return
        val local = localLatchedSize?.invoke()
        val matched = if (pending == "off") output.restored(local) else output.tier(local) == pending
        if (matched) {
            superResPendingAction = null
            superResLoadingLabel = null
            pushQualityToHost()
            inlineToast = when (pending) {
                "4k" -> "已开启 4K 超分"
                "2k" -> "已开启 2K 超分"
                else -> "已还原原生分辨率"
            }
        }
    }

    fun applyResolution(spec: String, width: Int, height: Int) {
        selectedResolution = spec
        if (spec == "FOLLOW_HOST") {
            requestSuperRes("off")
            return
        }
        nativeClient.sendHostCommand(
            QlinkNative.HOST_ACTION_SET_RESOLUTION,
            true,
            "$activeDisplayIndex:${width}x$height",
        )
    }

    fun triggerShowDesktop() {
        if (!viewOnly) sendChord(0x5B, 0x44) // Win+D
    }

    fun triggerExpandAllWindows() {
        if (!viewOnly) sendChord(0x5B, 0x09) // Win+Tab
    }

    fun triggerLockWorkstation() {
        nativeClient.sendHostCommand(QlinkNative.HOST_ACTION_LOCK, true, "")
    }

    fun triggerTaskManager() {
        nativeClient.sendHostCommand(QlinkNative.HOST_ACTION_OPEN_TASK_MANAGER, true, "")
    }

    fun triggerReboot() {
        nativeClient.sendHostCommand(QlinkNative.HOST_ACTION_REBOOT, true, "")
    }

    fun triggerShutdown() {
        nativeClient.sendHostCommand(QlinkNative.HOST_ACTION_SHUTDOWN, true, "")
    }

    fun triggerAutoUnlockNow(): Boolean {
        if (autoUnlockPassword.isEmpty()) return false
        nativeClient.sendHostCommand(QlinkNative.HOST_ACTION_UNLOCK_SESSION, true, autoUnlockPassword)
        return true
    }

    fun consumeFullscreenWindowToggle(nx: Float, ny: Float): Boolean {
        if (!fullscreenWindowGuideActive || viewOnly) return false
        fullscreenWindowGuideActive = false
        val arg = if (nx < 0f && ny < 0f) {
            "window:toggle_fullscreen:-1.0000,-1.0000"
        } else {
            String.format(
                java.util.Locale.US,
                "window:toggle_fullscreen:%.4f,%.4f",
                nx.coerceIn(0f, 1f),
                ny.coerceIn(0f, 1f),
            )
        }
        nativeClient.sendHostCommand(QlinkNative.HOST_ACTION_QUALITY, true, arg)
        return true
    }

    var cameraCapturing by mutableStateOf(false)

    fun syncHostCursorVisibility() {
        val lockedGameMouse = externalMouseMode == ExternalMouseMode.GAME_RELATIVE_LOCKED && externalMousePointerCaptured
        val useVirtualCursor = !viewOnly && !cameraCapturing && !lockedGameMouse &&
            (inputMode == ControlInputMode.MOUSE_POINTER || virtualMouseInTouch || precisionPointerMode || externalMousePointerActive)
        nativeClient.sendHostCommand(QlinkNative.HOST_ACTION_SET_CURSOR_VISIBLE, !useVirtualCursor, "")
    }

    private val mappedKeys = HeldInputs()
    private val mouseButtons = HeldInputs()
    val anyMouseHeld get() = mouseButtons.active
    val mouseSequence get() = mouseButtons.sequence
    var inputEpoch by mutableIntStateOf(0)
        private set

    fun mappedKey(vk: Int, down: Boolean) {
        if (down && viewOnly) return
        if (mappedKeys.change(vk, down)) nativeClient.sendKey(vk, 0, down)
    }

    fun mouseButton(button: Int, down: Boolean, x: Float? = null, y: Float? = null) {
        if (down && viewOnly) return
        if (!mouseButtons.change(button, down)) return
        when (button) {
            1 -> externalLeftButtonHeld = down
            2 -> externalRightButtonHeld = down
            3 -> externalMiddleButtonHeld = down
        }
        if (x != null && y != null) nativeClient.sendMouseButtonAt(x, y, button, down)
        else nativeClient.sendMouseButton(button, down)
    }

    fun releaseAllRemoteInput() {
        inputEpoch++
        mappedKeys.clear()
        mouseButtons.clear()
        externalLeftButtonHeld = false
        externalMiddleButtonHeld = false
        externalRightButtonHeld = false
        nativeClient.sendHostCommand(QlinkNative.HOST_ACTION_RELEASE_ALL_INPUT, false, "")
    }

    fun sendChord(vararg vks: Int) {
        if (viewOnly) return
        for (vk in vks) nativeClient.sendKey(vk, 0, true)
        for (vk in vks.reversed()) nativeClient.sendKey(vk, 0, false)
    }

    fun ingestEventJson(raw: String, onRemoteClipboard: (String) -> Unit, onRumble: (Int, Int) -> Unit) {
        val obj = runCatching { JSONObject(raw) }.getOrNull() ?: return
        val type = obj.optString("type")
        if (obj.has("connection_epoch") && !sessionEvents.accept(nativeClient.connectionEpoch(),
                obj.optLong("connection_epoch", -1L), obj.optLong("transport_attempt", -1L),
                if (obj.isNull("session_id")) null else obj.optString("session_id").takeIf { it.isNotBlank() },
                if (type == "connection_lifecycle") obj.optString("phase") else null)) return
        if (type.startsWith("pty_") && !ptyGate.accept(type,
                if (obj.has("pty_epoch")) obj.optLong("pty_epoch", -1L) else null,
                if (obj.has("request_ticket")) obj.optLong("request_ticket", 0L) else null)) return
        val sid = obj.optString("session_id", "").takeIf { !obj.isNull("session_id") && it.isNotBlank() }
        val nativeSession = if (sid != null && obj.optLong("connection_epoch", 0L) > 0L && obj.optLong("transport_attempt", -1L) >= 0L)
            io.qlink.viewer.SessionStamp(obj.optLong("connection_epoch"), obj.optLong("transport_attempt"), sid) else null
        if (nativeSession != null && (type == "host_status" ||
                (type == "connection_lifecycle" && obj.optString("phase") == "connected"))) currentHostSession = nativeSession
        when (type) {
            "telemetry_ex" -> {
                lastExtendedTelemetryElapsed = android.os.SystemClock.elapsedRealtime()
                lastTelemetryAtMs = System.currentTimeMillis()
                val cur = telemetry
                val aw = obj.optInt("active_width", 0)
                val ah = obj.optInt("active_height", 0)
                val afps = obj.optInt("active_fps", 0)
                val nextW = if (aw >= 320) aw else cur.activeWidth
                val nextH = if (ah >= 240) ah else cur.activeHeight
                val resLbl = when {
                    ah >= 240 -> "${ah}P"
                    else -> cur.resolutionLabel
                }
                val isRelay = if (obj.has("is_relay_only")) {
                    obj.optBoolean("is_relay_only", false)
                } else {
                    obj.optInt("route_code", 0) == 3
                }
                val parsedSubmittedFps = if (obj.has("submitted_fps") && !obj.isNull("submitted_fps")) {
                    obj.optDouble("submitted_fps", 0.0).toFloat().coerceAtLeast(0f)
                } else {
                    0f
                }
                val parsedRenderedFps = if (obj.has("rendered_fps") && !obj.isNull("rendered_fps")) {
                    obj.optDouble("rendered_fps", Double.NaN).toFloat().takeIf { it.isFinite() && it >= 0f }
                } else {
                    null
                }
                val capMs = obj.optDouble("cap_p50_ms", cur.capP50Ms.toDouble()).toFloat().coerceAtLeast(0f)
                val encMs = obj.optDouble("enc_p50_ms", cur.encP50Ms.toDouble()).toFloat().coerceAtLeast(0f)
                val netMs = obj.optDouble("net_fec_p50_ms", cur.netFecP50Ms.toDouble()).toFloat().coerceAtLeast(0f)
                val decMs = obj.optDouble("dec_p50_ms", cur.decP50Ms.toDouble()).toFloat().coerceAtLeast(0f)
                val presMs = obj.optDouble("present_p50_ms", cur.presentP50Ms.toDouble()).toFloat().coerceAtLeast(0f)
                val rawFrameDelayMs = obj.optDouble("frame_delay_ms", cur.frameDelayMs.toDouble()).toFloat().coerceAtLeast(0f)
                val additiveSum = capMs + encMs + netMs + decMs + presMs
                val effectiveDelay = if (rawFrameDelayMs > 0.05f) rawFrameDelayMs else additiveSum
                telemetry = cur.copy(
                    routeName = obj.optString("route", cur.routeName),
                    routeCode = obj.optInt("route_code", -1).takeIf { it in 0..3 },
                    isRelayOnly = isRelay,
                    rttMs = obj.optDouble("rtt_ms", cur.rttMs.toDouble()).toFloat(),
                    frameDelayMs = effectiveDelay,
                    fps = obj.optDouble("fps", cur.fps.toDouble()).toFloat(),
                    submittedFps = parsedSubmittedFps,
                    renderedFps = localTextureFps?.invoke() ?: parsedRenderedFps,
                    capP50Ms = capMs,
                    encP50Ms = encMs,
                    netFecP50Ms = netMs,
                    decP50Ms = decMs,
                    presentP50Ms = presMs,
                    fecUnrecFrames = obj.optInt("fec_unrec_frames", cur.fecUnrecFrames),
                    kbps = obj.optDouble("kbps", cur.kbps.toDouble()).toFloat(),
                    lossPct = obj.optDouble("loss_pct", cur.lossPct.toDouble()).toFloat(),
                    fecRecovered = obj.optInt("fec_recovered", cur.fecRecovered),
                    bytesRxTotal = obj.optLong("bytes_rx_total", cur.bytesRxTotal),
                    connectedSecs = obj.optLong("connected_secs", cur.connectedSecs),
                    hostIp = obj.optString("host_ip", cur.hostIp),
                    clientIp = obj.optString("client_ip", cur.clientIp),
                    codecName = obj.optString("codec", cur.codecName),
                    captureMode = obj.optString("capture_mode", cur.captureMode),
                    activeWidth = nextW,
                    activeHeight = nextH,
                    activeFps = if (afps > 0) afps else cur.activeFps,
                    resolutionLabel = resLbl,
                )
                if (superResPendingAction != null) {
                    reconcileSuperResConfirmation()
                }
            }
            "auth_challenge" -> {
                val ticket = io.qlink.viewer.AssistTicket(obj.optLong("connection_epoch"), obj.optLong("transport_attempt"), obj.optLong("challenge_generation"))
                if (!assistFence.accept(ticket)) return
                if (assistTicket != ticket) { assistSubmitting = false; authRejectedMessage = null }
                assistTicket = ticket
                authChallengeRequired = true
            }
            "auth_rejected" -> {
                val msg = obj.optString("message", "验证码校验失败")
                val nonAssistReject = msg.lowercase().contains("locked") ||
                    msg.contains("控制中") ||
                    msg.contains("接管") ||
                    msg.contains("断开") ||
                    msg.contains("本机") ||
                    msg.contains("disabled remote assistance")
                if (!nonAssistReject) {
                    val ticket = io.qlink.viewer.AssistTicket(obj.optLong("connection_epoch"), obj.optLong("transport_attempt"), obj.optLong("challenge_generation"))
                    if (ticket.challenge > 0) {
                        if (!assistFence.accept(ticket)) return
                        assistTicket = ticket
                    } else { clearAssistPrompt() }
                    assistSubmitting = false
                    authChallengeRequired = true
                } else clearAssistPrompt()
                authRejectedMessage = msg
            }
            "host_status" -> {
                if (obj.has("auth_accepted") && obj.optBoolean("auth_accepted", false)) {
                    clearAssistPrompt()
                    authRejectedMessage = null
                }
                val authMsg = obj.optString("auth_message", "")
                if (authMsg.isNotBlank() && authMsg != "ok" &&
                    (!authMsg.startsWith("input_") || obj.optBoolean("auth_accepted", false))) {
                    handleHostStatusMessage(authMsg)
                }
                val pMode = obj.optInt("privacy_mode", privacyMode.code)
                privacyMode = PrivacyMode.entries.firstOrNull { it.code == pMode } ?: privacyMode
                hostMuted = obj.optBoolean("host_muted", hostMuted)
                gamepadDriverReady = obj.optBoolean("gamepad_driver_ready", gamepadDriverReady)
                hostSessionLocked = obj.optBoolean("session_locked", hostSessionLocked)
                if (obj.has("capture_blocked_reason")) {
                    captureBlockedReason = obj.optString("capture_blocked_reason", "").trim()
                }
                val hasStructuredHostMeta = obj.optString("host_app_version", "").isNotBlank()
                if (obj.has("host_running_as_system")) {
                    val asSys = obj.optBoolean("host_running_as_system", false)
                    if (hasStructuredHostMeta || asSys) {
                        hostRunningAsSystem = asSys
                    }
                }
                if (obj.has("host_app_version")) {
                    hostAppVersion = obj.optString("host_app_version", "").trim()
                    returnedHost = nativeSession?.let { io.qlink.viewer.HostVersionReceipt(it, hostAppVersion) }
                }
                if (obj.has("last_update_result")) {
                    lastUpdateResult = obj.optString("last_update_result", "").trim()
                }
                if (!supportsCursorOmittedFlag && obj.has("hw_cursor_omitted_active")) {
                    lastFrameCursorOmitted = obj.optBoolean("hw_cursor_omitted_active", false)
                }
                val outputDisplays = obj.optJSONArray("displays")
                val outputIndex = obj.optInt("host_reported_active_display", -1)
                val actualDisplay = (0 until (outputDisplays?.length() ?: 0)).asSequence()
                    .mapNotNull { outputDisplays?.optJSONObject(it) }
                    .firstOrNull { outputIndex >= 0 && it.optInt("index", -1) == outputIndex }
                hostOutput = if (obj.optInt("host_reported_active_width") >= 320 && obj.optInt("host_reported_active_height") >= 240) {
                    io.qlink.viewer.HostOutputEvidence(
                        obj.optInt("host_reported_active_width"), obj.optInt("host_reported_active_height"), obj.optString("host_reported_encoder_name", ""),
                        actualDisplay?.takeIf { it.has("is_virtual") }?.optBoolean("is_virtual"),
                        actualDisplay?.optInt("width") ?: 0, actualDisplay?.optInt("height") ?: 0,
                        actualDisplay?.optInt("native_width") ?: 0, actualDisplay?.optInt("native_height") ?: 0,
                    )
                } else null
                activeDisplayIndex = obj.optInt("active_display", activeDisplayIndex)
                val encName = obj.optString("encoder_name", telemetry.encoderName)
                val aw = obj.optInt("active_width", telemetry.activeWidth)
                val ah = obj.optInt("active_height", telemetry.activeHeight)
                val resLbl = if (ah >= 240) "${ah}P" else telemetry.resolutionLabel
                telemetry = telemetry.copy(
                    encoderName = encName,
                    activeWidth = if (aw >= 320) aw else telemetry.activeWidth,
                    activeHeight = if (ah >= 240) ah else telemetry.activeHeight,
                    resolutionLabel = resLbl,
                )
                val arr: JSONArray? = obj.optJSONArray("displays")
                if (arr != null && arr.length() > 0) {
                    val parsed = mutableListOf<RemoteDisplayItem>()
                    for (i in 0 until arr.length()) {
                        val d = arr.optJSONObject(i) ?: continue
                        val modesArr = d.optJSONArray("supported_modes")
                        val modesList = mutableListOf<String>()
                        if (modesArr != null) {
                            for (mi in 0 until modesArr.length()) {
                                val ms = modesArr.optString(mi, "")
                                if (ms.isNotEmpty()) modesList.add(ms)
                            }
                        }
                        val w = d.optInt("width", 1920)
                        val h = d.optInt("height", 1080)
                        parsed.add(
                            RemoteDisplayItem(
                                index = d.optInt("index", i),
                                deviceName = d.optString("device_name", "DISPLAY${i + 1}"),
                                friendlyName = d.optString("friendly_name", "显示器 ${i + 1}"),
                                width = w,
                                height = h,
                                refreshHz = d.optInt("refresh_hz", 60),
                                scalePct = d.optInt("scale_pct", 100),
                                isPrimary = d.optBoolean("is_primary", i == 0),
                                isVirtual = d.optBoolean("is_virtual", false),
                                nativeWidth = d.optInt("native_width", w).takeIf { it > 0 } ?: w,
                                nativeHeight = d.optInt("native_height", h).takeIf { it > 0 } ?: h,
                                supportedModes = modesList,
                            )
                        )
                    }
                    displays.clear()
                    displays.addAll(parsed)
                }
                reconcileSuperResConfirmation()
            }
            "clipboard" -> {
                val text = obj.optString("text", "")
                if (clipboardSyncEnabled && text.isNotEmpty() && text != lastSyncedClipboard) {
                    lastSyncedClipboard = text
                    onRemoteClipboard(text)
                }
            }
            "rumble" -> {
                if (gamepadRumbleHaptic) {
                    onRumble(obj.optInt("large_motor", 0), obj.optInt("small_motor", 0))
                }
            }
            "cursor_shape" -> {
                cursorShapeId = obj.optInt("shape_id", 0)
                remoteCursorVisible = obj.optBoolean("visible", true)
            }
            "cursor_omitted_state" -> {
                supportsCursorOmittedFlag = true
                if (obj.has("cursor_omitted")) {
                    lastFrameCursorOmitted = obj.optBoolean("cursor_omitted", false)
                }
            }
            "pty_opening" -> {
                ptyConnected = false
                ptyError = null
                ptyEnded = false
            }
            "pty_ready" -> {
                ptyConnected = true
                ptyError = null
            }
            "pty_output" -> {
                val chunk = obj.optString("data", "")
                if (chunk.isNotEmpty()) {
                    ptyConnected = true
                    ptyError = null
                    val next = ptyOutput + chunk
                    ptyOutput = if (next.length > 64_000) next.takeLast(48_000) else next
                }
            }
            "pty_error" -> {
                ptyGate.close()
                ptyConnected = false
                ptyEnded = true
                val err = obj.optString("error")
                if (err.isNotBlank()) {
                    ptyError = err
                    ptyOutput += "\n[错误] $err\n"
                }
            }
            "pty_exit" -> {
                ptyGate.close()
                ptyConnected = false
                ptyEnded = true
                ptyOutput += "\n[终端已退出，返回码 ${obj.optInt("code", 0)}]\n"
            }
            "file_progress" -> {
                activeFileTransfer = FileTransferProgress(
                    direction = obj.optString("direction", "download"),
                    name = obj.optString("name", ""),
                    remotePath = obj.optString("remote_path", ""),
                    localPath = obj.optString("local_path", ""),
                    doneBytes = obj.optLong("done_bytes", 0L),
                    totalBytes = obj.optLong("total_bytes", 0L),
                    speedBps = obj.optLong("speed_bps", 0L),
                    resumedFrom = obj.optLong("resumed_from", 0L),
                    state = obj.optString("state", "running"),
                    error = obj.optString("error", "").takeIf { it.isNotBlank() },
                )
            }
        }
    }
}

internal fun resolveNextDisplayItem(
    displays: List<RemoteDisplayItem>,
    activeDisplayIndex: Int,
): RemoteDisplayItem? {
    if (displays.isEmpty()) return null
    val curPos = displays.indexOfFirst { it.index == activeDisplayIndex }
    val nextPos = if (curPos >= 0) (curPos + 1) % displays.size else 0
    return displays[nextPos]
}

internal fun resolveActiveResolutionSpec(
    activeWidth: Int,
    activeHeight: Int,
    displayWidth: Int?,
    displayHeight: Int?,
    selectedScalePct: Int,
    superResActive: Boolean,
    selectedResolution: String,
): String = when {
    superResActive && activeWidth >= 320 && activeHeight >= 240 ->
        "${activeWidth}x${activeHeight}"
    displayWidth != null && displayWidth >= 320 && displayHeight != null && displayHeight >= 240 ->
        "${displayWidth}x${displayHeight}"
    selectedScalePct >= 100 && activeWidth >= 320 && activeHeight >= 240 ->
        "${activeWidth}x${activeHeight}"
    else -> selectedResolution
}

internal fun formatUnlockFailedMessage(rawReason: String): String {
    val reason = rawReason.trim()
    return when {
        reason.contains("SECURE_DESKTOP_PRIVILEGE_REQUIRED", ignoreCase = true) ->
            "自动解锁失败：被控端需开启系统服务权限 (QlinkHostService) 才能操作 Windows 锁屏"
        reason.contains("UNLOCK_STILL_LOCKED", ignoreCase = true) ->
            "自动解锁失败：锁屏密码或 PIN 不正确，请核对后重试"
        reason.contains("UNLOCK_DESKTOP_ATTACH_FAILED", ignoreCase = true) ->
            "自动解锁失败：被控端无法附着安全桌面，请确认系统服务运行正常后重试"
        reason.isBlank() -> "自动解锁失败，请手动输入密码"
        else -> "自动解锁失败：$reason"
    }
}
