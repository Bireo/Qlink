package io.qlink.viewer.remote

import android.Manifest
import android.app.PictureInPictureParams
import android.content.ClipboardManager
import android.content.Context
import android.content.pm.ActivityInfo
import android.content.pm.PackageManager
import android.hardware.input.InputManager
import android.media.AudioFormat
import android.media.AudioRecord
import android.media.MediaRecorder
import android.net.ConnectivityManager
import android.net.NetworkCapabilities
import android.os.Build
import android.os.VibrationEffect
import android.os.Vibrator
import android.graphics.SurfaceTexture
import android.util.Rational
import android.view.InputDevice
import android.view.Surface as AndroidSurface
import android.view.TextureView
import android.view.inputmethod.InputMethodManager
import androidx.activity.ComponentActivity
import androidx.activity.compose.BackHandler
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.RepeatMode
import androidx.compose.animation.core.Spring
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.spring
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.slideInHorizontally
import androidx.compose.animation.slideInVertically
import androidx.compose.animation.slideOutHorizontally
import androidx.compose.animation.slideOutVertically
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.gestures.calculateCentroid
import androidx.compose.foundation.gestures.calculatePan
import androidx.compose.ui.input.pointer.changedToUp
import androidx.compose.foundation.gestures.calculateZoom
import androidx.compose.foundation.gestures.detectDragGestures
import androidx.compose.foundation.gestures.detectVerticalDragGestures
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.systemGestureExclusion
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.geometry.Rect
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material.icons.rounded.Edit
import androidx.compose.material.icons.rounded.PictureInPictureAlt
import androidx.compose.material.icons.rounded.ScreenRotation
import androidx.compose.material3.*
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.StrokeJoin
import androidx.compose.ui.graphics.lerp
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.platform.LocalSoftwareKeyboardController
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.IntSize
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.core.content.ContextCompat
import androidx.fragment.app.FragmentActivity
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import io.qlink.viewer.H264SurfaceDecoder
import io.qlink.viewer.authenticateSystemUnlock
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlin.math.abs
import kotlin.math.exp
import kotlin.math.hypot
import kotlin.math.min
import kotlin.math.pow
import kotlin.math.roundToInt

/**
 * Complete Modular Android Compact Standard Remote Desktop Workspace Shell.
 * 1:1 Parity with iOS (Zero Liquid Glass, Compact Controls, Aspect-Fitted Video Stage,
 * Zero-Offset Inverse Zoom/Pan Mouse Mapping, Live Mic Streaming, Hardware Peripherals, & Assist Auth).
 */
@Composable
fun RemoteWorkspaceShell(
    activity: ComponentActivity,
    hubWsUrl: String,
    targetId: String,
    targetName: String,
    isConnected: Boolean,
    hasFirstVideoFrame: Boolean = false,
    statusText: String,
    controller: RemoteSessionController,
    onSurfaceReady: (H264SurfaceDecoder) -> Unit,
    onSurfaceDestroyed: (H264SurfaceDecoder?) -> Unit,
    onFirstFrameRendered: () -> Unit = {},
    onToggleAudioOutput: (enabled: Boolean) -> Unit,
    onToggleRelayReconnect: (forceRelay: Boolean) -> Unit,
    onExit: () -> Unit,
) {
    val context = LocalContext.current
    val keymapStore = remember(context) { KeymapProfileStore(context) }

    var cursorX by remember { mutableFloatStateOf(0.5f) }
    var cursorY by remember { mutableFloatStateOf(0.5f) }
    var zoomScale by remember { mutableFloatStateOf(1f) }
    var panOffset by remember { mutableStateOf(Offset.Zero) }
    var decoderAspect by remember { mutableFloatStateOf(16f / 9f) }
    var hasDecoderAspect by remember { mutableStateOf(false) }
    var uiActivityTick by remember { mutableIntStateOf(0) }
    var showExitConfirm by remember { mutableStateOf(false) }
    var assistCodeDraft by remember { mutableStateOf("") }
    var middleButtonHeld by remember { mutableStateOf(false) }
    var connectHapticPlayed by remember { mutableStateOf(false) }
    var wasBackgrounded by remember { mutableStateOf(false) }
    var drawerExpanded by remember { mutableStateOf(false) }
    var drawerCanExpand by remember { mutableStateOf(true) }
    var drawerDragging by remember { mutableStateOf(false) }
    var drawerDragDeltaPx by remember { mutableFloatStateOf(0f) }
    var portraitStageHeightPx by remember { mutableIntStateOf(1600) }
    var stageWidthPx by remember { mutableIntStateOf(1080) }
    var keyboardPanelHeightPx by remember { mutableIntStateOf(0) }
    var portraitBarHeightPx by remember { mutableIntStateOf(0) }
    var landscapeRailWidthPx by remember { mutableIntStateOf(0) }
    val shellScope = rememberCoroutineScope()
    var resumeWatchdogJob by remember { mutableStateOf<Job?>(null) }
    var bgTimeoutJob by remember { mutableStateOf<Job?>(null) }
    val bgEpoch = remember { java.util.concurrent.atomic.AtomicLong(0L) }
    var bgEnteredMonoMs by remember { mutableLongStateOf(0L) }
    var micPermissionGranted by remember {
        mutableStateOf(
            ContextCompat.checkSelfPermission(context, Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED
        )
    }

    val micPermLauncher = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
        micPermissionGranted = granted
        if (!granted) {
            controller.micActive = false
            controller.inlineToast = "未授予麦克风权限，无法开启语音传声"
        }
    }

    fun bumpUiActivity() {
        uiActivityTick++
    }

    // Layered Android BackHandler: never traps or abruptly kills session
    BackHandler {
        when {
            showExitConfirm -> showExitConfirm = false
            controller.showFileTransferModal -> controller.showFileTransferModal = false
            controller.showTerminalModal -> controller.showTerminalModal = false
            controller.showPortForwardModal -> controller.showPortForwardModal = false
            controller.showGuideOverlay -> controller.showGuideOverlay = false
            controller.annotateMode -> controller.annotateMode = false
            controller.showKeymapEditor -> controller.showKeymapEditor = false
            controller.showKeyboard -> controller.showKeyboard = false
            controller.showDrawer -> controller.showDrawer = false
            else -> showExitConfirm = true
        }
    }

    // Detect cellular vs Wi-Fi once on session entry & sync haptics preference
    LaunchedEffect(Unit) {
        RemoteHaptics.globalEnabled = controller.keyClickHaptic
        val cm = context.getSystemService(Context.CONNECTIVITY_SERVICE) as? ConnectivityManager
        val caps = cm?.getNetworkCapabilities(cm.activeNetwork)
        val isCell = caps?.hasTransport(NetworkCapabilities.TRANSPORT_CELLULAR) == true
        val isWifi = caps?.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) == true
        controller.nativeClient.setCellularNetwork(isCell)
        controller.telemetry = controller.telemetry.copy(
            networkTypeLabel = if (isWifi) "Wi-Fi" else if (isCell) "Mobile data" else "Network",
        )
        if (isCell && !isWifi) {
            controller.inlineToast = "当前为移动网络，请注意流量消耗"
        }
    }

    // Live Hardware Peripherals Detection (`InputManager` Gamepad / Keyboard / Mouse)
    DisposableEffect(context) {
        val im = context.getSystemService(Context.INPUT_SERVICE) as? InputManager
        fun scanInputDevices() {
            var pads = 0
            var kbName: String? = null
            var mouseName: String? = null
            for (id in InputDevice.getDeviceIds()) {
                val dev = InputDevice.getDevice(id) ?: continue
                if (dev.isVirtual) continue
                val src = dev.sources
                if ((src and InputDevice.SOURCE_GAMEPAD) == InputDevice.SOURCE_GAMEPAD ||
                    (src and InputDevice.SOURCE_JOYSTICK) == InputDevice.SOURCE_JOYSTICK
                ) {
                    pads++
                }
                if ((src and InputDevice.SOURCE_KEYBOARD) == InputDevice.SOURCE_KEYBOARD &&
                    dev.keyboardType == InputDevice.KEYBOARD_TYPE_ALPHABETIC && kbName == null
                ) {
                    kbName = dev.name
                }
                if (((src and InputDevice.SOURCE_MOUSE) == InputDevice.SOURCE_MOUSE ||
                        (src and InputDevice.SOURCE_TOUCHPAD) == InputDevice.SOURCE_TOUCHPAD) && mouseName == null
                ) {
                    mouseName = dev.name
                }
            }
            controller.connectedGamepadCount = pads
            controller.connectedKeyboardName = kbName ?: "无"
            controller.connectedMouseName = mouseName ?: "无"
        }
        scanInputDevices()
        val listener = object : InputManager.InputDeviceListener {
            override fun onInputDeviceAdded(deviceId: Int) = scanInputDevices()
            override fun onInputDeviceRemoved(deviceId: Int) = scanInputDevices()
            override fun onInputDeviceChanged(deviceId: Int) = scanInputDevices()
        }
        im?.registerInputDeviceListener(listener, null)
        onDispose {
            im?.unregisterInputDeviceListener(listener)
        }
    }

    // Real 48kHz Stereo (with Mono-HAL auto-upmix fallback) Microphone Streaming -> `sendMicPcm`
    LaunchedEffect(isConnected, controller.micActive, controller.viewOnly, micPermissionGranted) {
        if (!isConnected || !controller.micActive || controller.viewOnly) return@LaunchedEffect
        if (!micPermissionGranted) {
            micPermLauncher.launch(Manifest.permission.RECORD_AUDIO)
            return@LaunchedEffect
        }
        withContext(Dispatchers.IO) {
            val sampleRate = 48_000
            var isStereo = true
            var minBuf = AudioRecord.getMinBufferSize(sampleRate, AudioFormat.CHANNEL_IN_STEREO, AudioFormat.ENCODING_PCM_16BIT)
            var record: AudioRecord? = if (minBuf > 0) {
                runCatching {
                    AudioRecord(
                        MediaRecorder.AudioSource.VOICE_COMMUNICATION,
                        sampleRate,
                        AudioFormat.CHANNEL_IN_STEREO,
                        AudioFormat.ENCODING_PCM_16BIT,
                        maxOf(minBuf * 2, 7680),
                    )
                }.getOrNull()?.takeIf { it.state == AudioRecord.STATE_INITIALIZED }
            } else null

            if (record == null) {
                isStereo = false
                minBuf = AudioRecord.getMinBufferSize(sampleRate, AudioFormat.CHANNEL_IN_MONO, AudioFormat.ENCODING_PCM_16BIT)
                if (minBuf > 0) {
                    record = runCatching {
                        AudioRecord(
                            MediaRecorder.AudioSource.VOICE_COMMUNICATION,
                            sampleRate,
                            AudioFormat.CHANNEL_IN_MONO,
                            AudioFormat.ENCODING_PCM_16BIT,
                            maxOf(minBuf * 2, 3840),
                        )
                    }.getOrNull()?.takeIf { it.state == AudioRecord.STATE_INITIALIZED }
                }
            }

            val rec = record ?: return@withContext
            try {
                rec.startRecording()
                if (isStereo) {
                    val buf = ShortArray(1920) // 20ms @ 48kHz stereo
                    while (isActive) {
                        val n = rec.read(buf, 0, buf.size)
                        if (n > 0) {
                            controller.nativeClient.sendMicPcm(if (n == buf.size) buf else buf.copyOf(n))
                        }
                    }
                } else {
                    val mono = ShortArray(960)
                    val stereo = ShortArray(1920)
                    while (isActive) {
                        val n = rec.read(mono, 0, mono.size)
                        if (n > 0) {
                            for (i in 0 until n) {
                                stereo[i * 2] = mono[i]
                                stereo[i * 2 + 1] = mono[i]
                            }
                            controller.nativeClient.sendMicPcm(if (n == mono.size) stereo else stereo.copyOf(n * 2))
                        }
                    }
                }
            } finally {
                runCatching { rec.stop() }
                runCatching { rec.release() }
            }
        }
    }

    // Auto-hide toolbar timer (`NEVER` / `FULLSCREEN` / `ALWAYS`)
    LaunchedEffect(
        controller.autoHideToolbar,
        controller.isLandscape,
        controller.toolbarCollapsed,
        controller.showDrawer,
        controller.showKeyboard,
        controller.showKeymapEditor,
        uiActivityTick,
    ) {
        if (controller.toolbarCollapsed || controller.showDrawer || controller.showKeyboard || controller.showKeymapEditor) {
            return@LaunchedEffect
        }
        val shouldHide = controller.autoHideToolbar == AutoHideToolbarMode.ALWAYS ||
            (controller.autoHideToolbar == AutoHideToolbarMode.FULLSCREEN && controller.isLandscape)
        if (!shouldHide) return@LaunchedEffect
        delay(if (controller.autoHideToolbar == AutoHideToolbarMode.ALWAYS) 2000L else 2400L)
        if (!controller.showDrawer && !controller.showKeyboard && !controller.showKeymapEditor) {
            controller.toolbarCollapsed = true
        }
    }

    LaunchedEffect(controller.showDrawer) {
        if (!controller.showDrawer) {
            drawerExpanded = false
            drawerCanExpand = true
            drawerDragging = false
            drawerDragDeltaPx = 0f
        }
    }

    // Auto-clear transient inlineToast after 2.0s
    LaunchedEffect(controller.inlineToast) {
        if (controller.inlineToast != null) {
            delay(2000)
            controller.inlineToast = null
        }
    }

    // Auto-clear compact control-request nudge capsule after 6s
    LaunchedEffect(controller.controlNudgeBanner) {
        val current = controller.controlNudgeBanner
        if (current != null) {
            delay(6000)
            if (controller.controlNudgeBanner == current) {
                controller.controlNudgeBanner = null
            }
        }
    }

    // Keep Android LTPO display unlocked at native high refresh rate (>=120Hz when supported)
    // so UI overlays, virtual cursor, and remote stream never get clamped down to 60Hz.
    DisposableEffect(activity, isConnected, controller.targetFps) {
        val activeDisplay = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) activity.display else @Suppress("DEPRECATION") activity.windowManager.defaultDisplay
        val maxHz = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.M) {
            activeDisplay?.supportedModes?.maxOfOrNull { it.refreshRate } ?: 120f
        } else 60f
        val lp = activity.window.attributes
        if (isConnected) {
            lp.preferredRefreshRate = maxOf(controller.targetFps.coerceIn(60, 144).toFloat(), maxHz)
            runCatching { activity.window.attributes = lp }
        }
        onDispose {
            val resetLp = activity.window.attributes
            resetLp.preferredRefreshRate = maxHz
            runCatching { activity.window.attributes = resetLp }
        }
    }

    // Safety auto-clear for Super-Res loading pill if Host reply is delayed (15s for real Solo VDD startup)
    LaunchedEffect(controller.superResPendingAction) {
        val pending = controller.superResPendingAction ?: return@LaunchedEffect
        delay(15_000)
        if (controller.superResPendingAction == pending) {
            controller.superResPendingAction = null
            controller.superResLoadingLabel = null
            controller.inlineToast = if (pending == "off") "已请求还原原生分辨率" else "超分启动超时，请检查被控端虚拟屏驱动状态"
        }
    }

    // Remote Host Update: detect unresponsive legacy Host (no ack within 12s)
    LaunchedEffect(controller.hostUpdateActive, controller.hostUpdateStageIndex, controller.hostUpdateAwaitingReconnect, controller.hostUpdateFailed) {
        if (controller.hostUpdateActive && controller.hostUpdateStageIndex == 0 && !controller.hostUpdateAwaitingReconnect && !controller.hostUpdateFailed) {
            delay(12_000)
            if (controller.hostUpdateActive && controller.hostUpdateStageIndex == 0 && !controller.hostUpdateAwaitingReconnect && !controller.hostUpdateFailed) {
                controller.hostUpdateFailed = true
                controller.hostUpdateStatusText = "被控端未响应更新指令（旧版被控端需先手动升级一次）"
            }
        }
    }

    // Remote Host Update: track disconnect during restart & automatically restore connection on first frame
    LaunchedEffect(isConnected, hasFirstVideoFrame, controller.hostUpdateActive, controller.hostUpdateAwaitingReconnect) {
        if (!controller.hostUpdateActive || !controller.hostUpdateAwaitingReconnect) return@LaunchedEffect
        if (!isConnected) {
            controller.hostUpdateSawDisconnect = true
            controller.hostUpdateStageIndex = 4
            controller.hostUpdateStatusText = "被控端安装重启中，正在自动重连..."
        } else if (hasFirstVideoFrame && controller.hostUpdateSawDisconnect) {
            controller.dismissRemoteHostUpdate()
            controller.inlineToast = "被控端更新完成，已自动恢复连接"
        }
    }

    // Remote Host Update: auto-reconnect loop while Host installs update and restarts
    val latestIsConnected by rememberUpdatedState(isConnected)
    val latestOnReconnect by rememberUpdatedState(onToggleRelayReconnect)
    LaunchedEffect(controller.hostUpdateActive, controller.hostUpdateAwaitingReconnect) {
        if (!controller.hostUpdateActive || !controller.hostUpdateAwaitingReconnect) return@LaunchedEffect
        val startedMs = android.os.SystemClock.elapsedRealtime()
        while (controller.hostUpdateActive && controller.hostUpdateAwaitingReconnect) {
            delay(3500)
            if (!controller.hostUpdateActive || !controller.hostUpdateAwaitingReconnect) break
            if (android.os.SystemClock.elapsedRealtime() - startedMs > 120_000L) {
                controller.hostUpdateFailed = true
                controller.hostUpdateAwaitingReconnect = false
                controller.hostUpdateStatusText = "等待被控端重启超时，请检查被控电脑状态"
                break
            }
            if (!latestIsConnected) {
                controller.hostUpdateSawDisconnect = true
                controller.hostUpdateStageIndex = 4
                controller.hostUpdateStatusText = "等待被控端重启完成，正在自动重连..."
                latestOnReconnect(controller.forceRelayBoost)
            }
        }
    }

    fun runWithSystemUnlockAuth(
        title: String,
        subtitle: String,
        cancelMessage: String,
        onVerified: () -> Unit,
    ) {
        val fragActivity = activity as? FragmentActivity
        if (fragActivity == null) {
            onVerified()
            return
        }
        // Protect active session while Android system BiometricPrompt / Keyguard PIN screen is shown
        controller.suppressBackgroundDisconnectUntilMs =
            android.os.SystemClock.elapsedRealtime() + 90_000L
        authenticateSystemUnlock(
            activity = fragActivity,
            title = title,
            subtitle = subtitle,
            onAuthenticated = {
                controller.suppressBackgroundDisconnectUntilMs =
                    android.os.SystemClock.elapsedRealtime() + 3_000L
                onVerified()
            },
            onCancelledOrFailed = { _ ->
                controller.suppressBackgroundDisconnectUntilMs =
                    android.os.SystemClock.elapsedRealtime() + 3_000L
                controller.inlineToast = cancelMessage
            },
        )
    }

    // Track whether we already prompted system unlock for the current Windows lock-screen episode
    var unlockPromptedThisLockCycle by remember { mutableStateOf(false) }

    // Push initial quality/security policies once connected (never blindly type password on connect!)
    LaunchedEffect(isConnected) {
        if (isConnected) {
            controller.pushQualityToHost()
            if (controller.hostMuted) controller.applyHostMute(true)
            if (controller.privacyMode != PrivacyMode.OFF) controller.applyPrivacyMode(controller.privacyMode)
            if (controller.lockOnDisconnect) controller.applyLockOnDisconnect(true)
        } else {
            controller.hostSessionLocked = false
            unlockPromptedThisLockCycle = false
        }
    }

    // Authoritative lock-screen gated auto-unlock: triggers ONCE per lock episode via phone Biometric/PIN
    LaunchedEffect(
        isConnected,
        controller.hostSessionLocked,
        controller.autoUnlockEnabled,
        controller.autoUnlockPassword,
        controller.authChallengeRequired,
        controller.isPipMode,
    ) {
        if (!isConnected || !controller.hostSessionLocked) {
            unlockPromptedThisLockCycle = false
            return@LaunchedEffect
        }
        if (controller.autoUnlockEnabled &&
            controller.autoUnlockPassword.isNotEmpty() &&
            !unlockPromptedThisLockCycle &&
            !controller.authChallengeRequired &&
            !controller.isPipMode
        ) {
            unlockPromptedThisLockCycle = true
            delay(220L)
            if (!isConnected || !controller.hostSessionLocked || !controller.autoUnlockEnabled) return@LaunchedEffect
            runWithSystemUnlockAuth(
                title = "验证手机身份以自动解锁电脑",
                subtitle = "检测到被控电脑处于锁屏状态，通过验证后将自动解锁",
                cancelMessage = "已取消自动解锁",
                onVerified = {
                    if (controller.triggerAutoUnlockNow()) {
                        controller.inlineToast = "验证通过，正在自动解锁电脑..."
                    }
                },
            )
        }
    }

    // Active first-frame IDR watchdog (paused while waiting for assist-code prompt)
    LaunchedEffect(isConnected, hasFirstVideoFrame, controller.authChallengeRequired) {
        if (!isConnected || hasFirstVideoFrame) return@LaunchedEffect
        delay(500)
        while (isConnected && !hasFirstVideoFrame) {
            if (!controller.authChallengeRequired) {
                controller.nativeClient.requestIdr()
            }
            delay(900)
        }
    }

    // Bidirectional local clipboard -> Host sync
    LaunchedEffect(isConnected, controller.clipboardSyncEnabled, controller.viewOnly) {
        if (!isConnected || !controller.clipboardSyncEnabled || controller.viewOnly) return@LaunchedEffect
        val cm = context.getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager ?: return@LaunchedEffect
        val listener = ClipboardManager.OnPrimaryClipChangedListener {
            val txt = cm.primaryClip?.getItemAt(0)?.coerceToText(context)?.toString() ?: return@OnPrimaryClipChangedListener
            if (txt.isNotEmpty() && txt != controller.lastSyncedClipboard) {
                controller.lastSyncedClipboard = txt
                controller.nativeClient.sendClipboard(txt)
            }
        }
        cm.addPrimaryClipChangedListener(listener)
        try {
            kotlinx.coroutines.awaitCancellation()
        } finally {
            cm.removePrimaryClipChangedListener(listener)
        }
    }

    fun toggleOrientation() {
        val nextLand = !controller.isLandscape
        controller.isLandscape = nextLand
        runCatching {
            activity.requestedOrientation = if (nextLand) {
                ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE
            } else {
                ActivityInfo.SCREEN_ORIENTATION_PORTRAIT
            }
        }
        bumpUiActivity()
    }

    // Req 8b & 14: Automatically sync host native cursor visibility (hidden in virtual mouse mode, visible in watch-only/touch mode)
    LaunchedEffect(isConnected, controller.viewOnly, controller.inputMode, controller.virtualMouseInTouch) {
        if (isConnected) {
            controller.syncHostCursorVisibility()
        } else {
            connectHapticPlayed = false
        }
    }

    // Perceptible gentle double-pulse haptic once when connection succeeds & first desktop frame displays
    LaunchedEffect(hasFirstVideoFrame) {
        if (hasFirstVideoFrame && !connectHapticPlayed) {
            connectHapticPlayed = true
            RemoteHaptics.connectSuccess(context, controller.keyClickHaptic)
        }
    }

    // Native Android Background Lifecycle Guard (35s grace window, zero false-kill):
    // - Only triggers on true ON_STOP (NEVER on ON_PAUSE dialogs/IME/notification-shade/split-screen).
    // - Exempts PiP, configuration changes (rotation/foldable), active file-transfer modal, and external picker leases.
    // - Uses monotonic elapsedRealtime + atomic bgEpoch to prevent stale timer races & Doze ghost freezes.
    val curConnected by rememberUpdatedState(isConnected)
    val curInPip by rememberUpdatedState(controller.isPipMode)
    val curReconnect by rememberUpdatedState(onToggleRelayReconnect)
    val curExit by rememberUpdatedState(onExit)
    val bgAutoDisconnectMs = 35_000L
    DisposableEffect(activity) {
        val observer = LifecycleEventObserver { _, event ->
            when (event) {
                Lifecycle.Event.ON_STOP -> {
                    val inAndroidPip = Build.VERSION.SDK_INT >= Build.VERSION_CODES.N && activity.isInPictureInPictureMode
                    val exempt = curInPip ||
                        inAndroidPip ||
                        activity.isChangingConfigurations ||
                        controller.isExiting ||
                        controller.showFileTransferModal ||
                        android.os.SystemClock.elapsedRealtime() < controller.suppressBackgroundDisconnectUntilMs
                    if (!exempt && curConnected) {
                        wasBackgrounded = true
                        middleButtonHeld = false
                        resumeWatchdogJob?.cancel()
                        bgTimeoutJob?.cancel()
                        val token = bgEpoch.incrementAndGet()
                        bgEnteredMonoMs = android.os.SystemClock.elapsedRealtime()
                        bgTimeoutJob = shellScope.launch {
                            delay(bgAutoDisconnectMs)
                            // Re-verify all anti-false-kill guards right before disconnecting
                            val stillExempt = curInPip ||
                                (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N && activity.isInPictureInPictureMode) ||
                                activity.isChangingConfigurations ||
                                controller.isExiting ||
                                controller.showFileTransferModal ||
                                android.os.SystemClock.elapsedRealtime() < controller.suppressBackgroundDisconnectUntilMs
                            if (token == bgEpoch.get() && wasBackgrounded && curConnected && !stillExempt) {
                                wasBackgrounded = false
                                bgEnteredMonoMs = 0L
                                controller.micActive = false
                                controller.inlineToast = "后台超时，已断开"
                                curExit()
                            }
                        }
                    }
                }
                Lifecycle.Event.ON_RESUME -> {
                    // Immediately invalidate any pending background disconnect timer first!
                    bgEpoch.incrementAndGet()
                    bgTimeoutJob?.cancel()
                    bgTimeoutJob = null
                    if (wasBackgrounded && !curInPip) {
                        val elapsedBgMs = if (bgEnteredMonoMs > 0L) {
                            android.os.SystemClock.elapsedRealtime() - bgEnteredMonoMs
                        } else {
                            0L
                        }
                        wasBackgrounded = false
                        bgEnteredMonoMs = 0L
                        if (curConnected && elapsedBgMs >= bgAutoDisconnectMs) {
                            // System Doze suspended the coroutine beyond 35s: cleanly disconnect to avoid ghost freeze!
                            controller.micActive = false
                            controller.inlineToast = "后台超时，已断开"
                            curExit()
                        } else if (!curConnected) {
                            curReconnect(controller.forceRelayBoost)
                        } else {
                            val beforeTs = controller.lastVideoFrameAtMs
                            controller.nativeClient.requestIdr()
                            resumeWatchdogJob?.cancel()
                            resumeWatchdogJob = shellScope.launch {
                                delay(1500L)
                                if (!curConnected || controller.lastVideoFrameAtMs <= beforeTs) {
                                    curReconnect(controller.forceRelayBoost)
                                }
                            }
                        }
                    }
                }
                else -> {}
            }
        }
        activity.lifecycle.addObserver(observer)
        onDispose {
            bgEpoch.incrementAndGet()
            bgTimeoutJob?.cancel()
            resumeWatchdogJob?.cancel()
            activity.lifecycle.removeObserver(observer)
        }
    }

    // Req 13: Track Android native PiP state reactively via MainActivity.onPictureInPictureModeChanged so video fills PiP cleanly and never crashes on restore
    val mainActivityPip = (activity as? io.qlink.viewer.MainActivity)?.isInPipModeState ?: false
    val isInAndroidPip = mainActivityPip || (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N && activity.isInPictureInPictureMode)
    LaunchedEffect(isInAndroidPip) {
        controller.isPipMode = isInAndroidPip
    }

    fun triggerPip() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            val entered = runCatching {
                val params = PictureInPictureParams.Builder()
                    .setAspectRatio(Rational(16, 9))
                    .build()
                activity.enterPictureInPictureMode(params)
            }.getOrDefault(false)
            if (entered) {
                controller.showDrawer = false
                controller.showKeyboard = false
                controller.isPipMode = true
            } else {
                controller.isPipMode = false
                controller.inlineToast = "当前系统不支持或已禁用画中画权限"
            }
        } else {
            controller.inlineToast = "当前系统版本不支持画中画小窗模式"
        }
    }

    DisposableEffect(Unit) {
        onDispose {
            controller.micActive = false
            runCatching {
                activity.requestedOrientation = ActivityInfo.SCREEN_ORIENTATION_UNSPECIFIED
            }
            controller.isLandscape = false
        }
    }

    // Exclude WindowInsets.ime from stage padding so soft keyboard NEVER squashes/shrinks the desktop video;
    // instead we smoothly pan the desktop upward via GPU `keyboardPanY` and restore on keyboard dismiss!
    val safeMod = if (controller.adaptiveNotchAvoidance) {
        Modifier.windowInsetsPadding(WindowInsets.displayCutout.union(WindowInsets.systemBars))
    } else {
        Modifier
    }
    val activeDisp = controller.displays.firstOrNull { it.index == controller.activeDisplayIndex }
    val fallbackAspect = activeDisp?.let {
        it.width.coerceAtLeast(1).toFloat() / it.height.coerceAtLeast(1).toFloat()
    } ?: (16f / 9f)
    val effectiveAspect = if (hasDecoderAspect) decoderAspect else fallbackAspect

    val shellDensity = LocalDensity.current
    val keyboardController = LocalSoftwareKeyboardController.current
    val inputMethodManager = remember(activity) {
        activity.getSystemService(Context.INPUT_METHOD_SERVICE) as? InputMethodManager
    }
    fun dismissSoftKeyboard() {
        keyboardController?.hide()
        val focused = activity.currentFocus
        if (focused != null) {
            inputMethodManager?.hideSoftInputFromWindow(focused.windowToken, 0)
            focused.clearFocus()
        } else {
            activity.window?.decorView?.windowToken?.let { tok ->
                inputMethodManager?.hideSoftInputFromWindow(tok, 0)
            }
        }
    }
    val imeBottomPx = WindowInsets.ime.getBottom(shellDensity)
    val imeVisible = imeBottomPx > 24
    val activeKeyboardPanelPx = if (controller.showKeyboard) keyboardPanelHeightPx else 0
    val imeBarReservePx = with(shellDensity) { 46.dp.toPx() }.roundToInt()
    val occludedKeyboardPx = if (controller.showKeyboard) {
        maxOf(imeBottomPx + imeBarReservePx, activeKeyboardPanelPx)
    } else {
        imeBottomPx
    }
    val targetKeyboardPanY = remember(
        occludedKeyboardPx,
        cursorY,
        zoomScale,
        panOffset.y,
        portraitStageHeightPx,
        stageWidthPx,
        effectiveAspect,
    ) {
        if (occludedKeyboardPx <= 16) {
            0f
        } else {
            val bw = stageWidthPx.coerceAtLeast(1).toFloat()
            val bh = portraitStageHeightPx.coerceAtLeast(1).toFloat()
            val aspect = effectiveAspect.coerceIn(0.3f, 4.0f)
            val vidH = if (bw / bh > aspect) bh else (bw / aspect)
            val vy0 = (bh - vidH) * 0.5f
            val baseY = vy0 + cursorY * vidH
            val anchorY = (baseY - bh * 0.5f) * zoomScale.coerceAtLeast(1f) + bh * 0.5f + panOffset.y
            val marginPx = with(shellDensity) { 44.dp.toPx() }
            val safeBottomY = maxOf(with(shellDensity) { 56.dp.toPx() }, bh - occludedKeyboardPx - marginPx)
            if (anchorY > safeBottomY) {
                val needed = -(anchorY - safeBottomY)
                val maxShift = -minOf(bh * 0.78f, occludedKeyboardPx + marginPx)
                needed.coerceAtLeast(maxShift)
            } else {
                0f
            }
        }
    }
    val animatedKeyboardPanY by animateFloatAsState(
        targetValue = targetKeyboardPanY,
        animationSpec = spring(dampingRatio = 0.88f, stiffness = Spring.StiffnessMediumLow),
        label = "keyboard_viewport_pan_y",
    )
    val showActionBar = !isInAndroidPip && !controller.viewOnly && !controller.toolbarCollapsed &&
        !controller.showKeyboard && !imeVisible && occludedKeyboardPx <= 24 &&
        !controller.showKeymapEditor && isConnected && hasFirstVideoFrame && !controller.isMobileTarget

    // Auto-follow hosted phone's portrait/landscape orientation when controlling a mobile device
    LaunchedEffect(controller.isMobileTarget, controller.mobileRotationDeg, controller.mobileOrientationLock) {
        if (!controller.isMobileTarget) return@LaunchedEffect
        val targetLand = when (controller.mobileOrientationLock) {
            MobileOrientationLock.AUTO_FOLLOW -> controller.mobileRotationDeg == 90 || controller.mobileRotationDeg == 270
            MobileOrientationLock.LOCK_PORTRAIT -> false
            MobileOrientationLock.LOCK_LANDSCAPE -> true
        }
        if (controller.isLandscape != targetLand) {
            controller.isLandscape = targetLand
            runCatching {
                activity.requestedOrientation = if (targetLand) {
                    ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE
                } else {
                    ActivityInfo.SCREEN_ORIENTATION_PORTRAIT
                }
            }
        }
    }
    val stageEndPad = if (controller.isLandscape && showActionBar) {
        with(shellDensity) { landscapeRailWidthPx.toDp() }
    } else {
        0.dp
    }
    val stageBottomPad = if (!controller.isLandscape && showActionBar) {
        with(shellDensity) { portraitBarHeightPx.toDp() }
    } else {
        0.dp
    }

    Box(
        modifier = Modifier
            .fillMaxSize()
            .background(RemoteColors.CanvasBlack),
    ) {
        // SINGLE PERSISTENT Video Stage (never unmounted across Portrait <-> Landscape rotation,
        // eliminating TextureView + MediaCodec teardown/recreation crashes on Android!)
        Box(
            modifier = Modifier
                .fillMaxSize()
                .padding(end = stageEndPad, bottom = stageBottomPad)
                .onSizeChanged {
                    stageWidthPx = it.width.coerceAtLeast(1)
                    portraitStageHeightPx = it.height.coerceAtLeast(1)
                }
                .then(safeMod),
        ) {
            RemoteVideoTouchStage(
                controller = controller,
                isConnected = isConnected,
                hasFirstVideoFrame = hasFirstVideoFrame,
                statusText = statusText,
                videoAspect = effectiveAspect,
                zoomScale = zoomScale,
                panOffset = panOffset,
                keyboardPanY = animatedKeyboardPanY,
                cursorX = cursorX,
                cursorY = cursorY,
                onCursorMoved = { nx, ny -> cursorX = nx; cursorY = ny },
                onZoomPanChanged = { z, p -> zoomScale = z; panOffset = p },
                onDecoderAspectChanged = {
                    decoderAspect = it
                    hasDecoderAspect = true
                },
                onSurfaceReady = onSurfaceReady,
                onSurfaceDestroyed = onSurfaceDestroyed,
                onFirstFrameRendered = onFirstFrameRendered,
                middleButtonHeld = middleButtonHeld,
                onReconnect = { onToggleRelayReconnect(controller.forceRelayBoost) },
                onExit = onExit,
            )

            // Target-Adaptive Mobile-to-Mobile Direct Multi-Touch Overlay (active only when target is a phone)
            if (!isInAndroidPip &&
                controller.targetProfile == RemoteTargetProfile.MOBILE_CONTROL &&
                !controller.mobileLocalZoomMode &&
                !controller.annotateMode &&
                !controller.showDrawer &&
                isConnected &&
                hasFirstVideoFrame
            ) {
                MobileDirectTouchOverlay(
                    controller = controller,
                    videoAspect = effectiveAspect,
                    onUserActivity = { uiActivityTick++ },
                )
            }

            if (controller.isMobileTarget && isConnected) {
                MobilePrivacyStatusOverlay(
                    privacyPaused = controller.mobilePrivacyPaused,
                    secureBlocked = controller.mobileSecureBlocked,
                )
            }

            // Screen Annotation Drawing Overlay (Watch-Only & Controller modes)
            var annStrokeSeq by remember { mutableStateOf(1L) }
            val annStrokes = remember { mutableStateListOf<Pair<List<Offset>, Long>>() }
            val currentStroke = remember { mutableStateListOf<Offset>() }
            var annSentCount by remember { mutableStateOf(0) }
            var annLastFlushMs by remember { mutableStateOf(0L) }
            var annSize by remember { mutableStateOf(IntSize(1, 1)) }
            fun flushAnnDelta(force: Boolean) {
                if (annSentCount >= currentStroke.size) return
                val nowMs = System.currentTimeMillis()
                val unsent = currentStroke.size - annSentCount
                if (!force && unsent < 10 && nowMs - annLastFlushMs < 28L) return
                val flat = FloatArray(unsent * 2)
                for (i in 0 until unsent) {
                    val p = currentStroke[annSentCount + i]
                    flat[i * 2] = p.x
                    flat[i * 2 + 1] = p.y
                }
                annSentCount = currentStroke.size
                annLastFlushMs = nowMs
                controller.nativeClient.sendAnnotationStroke(
                    annStrokeSeq,
                    0xFFFF3B5C.toInt(),
                    4f,
                    flat,
                )
            }
            val curAnnAspect by rememberUpdatedState(effectiveAspect.coerceIn(0.3f, 4.0f))
            val curAnnZoom by rememberUpdatedState(zoomScale)
            val curAnnPan by rememberUpdatedState(panOffset)
            val curAnnKeyboardPanY by rememberUpdatedState(animatedKeyboardPanY)
            LaunchedEffect(annStrokes.size) {
                while (annStrokes.isNotEmpty()) {
                    delay(250L)
                    val now = System.currentTimeMillis()
                    annStrokes.removeAll { now - it.second >= 8000L }
                }
            }
            fun mapAnnTouchToDesktop(pt: Offset, canvasSize: IntSize): Offset {
                val bw = canvasSize.width.coerceAtLeast(1).toFloat()
                val bh = canvasSize.height.coerceAtLeast(1).toFloat()
                val aspect = curAnnAspect
                val vidW = if (bw / bh > aspect) bh * aspect else bw
                val vidH = if (bw / bh > aspect) bh else bw / aspect
                val vx0 = (bw - vidW) * 0.5f
                val vy0 = (bh - vidH) * 0.5f
                val z = curAnnZoom.coerceAtLeast(1f)
                val unzoomedX = (pt.x - bw * 0.5f - curAnnPan.x) / z + bw * 0.5f
                val unzoomedY = (pt.y - bh * 0.5f - curAnnPan.y - curAnnKeyboardPanY) / z + bh * 0.5f
                val nx = ((unzoomedX - vx0) / vidW.coerceAtLeast(1f)).coerceIn(0f, 1f)
                val ny = ((unzoomedY - vy0) / vidH.coerceAtLeast(1f)).coerceIn(0f, 1f)
                return Offset(nx, ny)
            }
            fun mapDesktopToAnnScreen(norm: Offset, bw: Float, bh: Float): Offset {
                val aspect = curAnnAspect
                val vidW = if (bw / bh > aspect) bh * aspect else bw
                val vidH = if (bw / bh > aspect) bh else bw / aspect
                val vx0 = (bw - vidW) * 0.5f
                val vy0 = (bh - vidH) * 0.5f
                val baseX = vx0 + norm.x * vidW
                val baseY = vy0 + norm.y * vidH
                val z = curAnnZoom.coerceAtLeast(1f)
                return Offset(
                    (baseX - bw * 0.5f) * z + bw * 0.5f + curAnnPan.x,
                    (baseY - bh * 0.5f) * z + bh * 0.5f + curAnnPan.y + curAnnKeyboardPanY,
                )
            }
            if (!isInAndroidPip && controller.annotateMode && isConnected && hasFirstVideoFrame && !controller.showDrawer && !controller.showKeymapEditor) {
                androidx.compose.foundation.Canvas(
                    modifier = Modifier
                        .fillMaxSize()
                        .onSizeChanged { annSize = it }
                        .pointerInput(Unit) {
                            detectDragGestures(
                                onDragStart = { start ->
                                    annStrokeSeq += 1L
                                    currentStroke.clear()
                                    annSentCount = 0
                                    val pt = mapAnnTouchToDesktop(start, annSize)
                                    currentStroke.add(pt)
                                    flushAnnDelta(force = true)
                                },
                                onDragEnd = {
                                    flushAnnDelta(force = true)
                                    if (currentStroke.isNotEmpty()) {
                                        annStrokes.add(currentStroke.toList() to System.currentTimeMillis())
                                        currentStroke.clear()
                                    }
                                    annSentCount = 0
                                },
                                onDragCancel = {
                                    flushAnnDelta(force = true)
                                    currentStroke.clear()
                                    annSentCount = 0
                                },
                            ) { change, _ ->
                                change.consume()
                                val pt = mapAnnTouchToDesktop(change.position, annSize)
                                val last = currentStroke.lastOrNull()
                                if (last == null || kotlin.math.hypot((pt.x - last.x).toDouble(), (pt.y - last.y).toDouble()) >= 0.0035) {
                                    if (currentStroke.size < 1024) {
                                        currentStroke.add(pt)
                                        flushAnnDelta(force = false)
                                    }
                                }
                            }
                        },
                ) {
                    val strokeColor = Color(0xFFFF3B5C)
                    fun drawNormStroke(pts: List<Offset>) {
                        if (pts.size < 2) return
                        for (i in 0 until pts.size - 1) {
                            drawLine(
                                color = strokeColor,
                                start = mapDesktopToAnnScreen(pts[i], size.width, size.height),
                                end = mapDesktopToAnnScreen(pts[i + 1], size.width, size.height),
                                strokeWidth = 6f,
                                cap = androidx.compose.ui.graphics.StrokeCap.Round,
                            )
                        }
                    }
                    annStrokes.forEach { (pts, _) -> drawNormStroke(pts) }
                    drawNormStroke(currentStroke)
                }
            }

            // Req 14: Watch-Only Mode minimal controls — Annotate & Clear (Rotate/Exit live in the Floating Orb drawer)
            if (!isInAndroidPip && (controller.viewOnly || controller.annotateMode) && !controller.showDrawer && !controller.showKeymapEditor && isConnected && hasFirstVideoFrame) {
                Row(
                    modifier = Modifier
                        .align(Alignment.TopEnd)
                        .padding(top = 10.dp, end = 12.dp),
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Surface(
                        onClick = {
                            controller.annotateMode = !controller.annotateMode
                            if (!controller.annotateMode) {
                                currentStroke.clear()
                                annStrokes.clear()
                                annSentCount = 0
                            } else {
                                controller.inlineToast = "已开启屏幕批注，在画面滑动即可标注"
                            }
                        },
                        shape = CircleShape,
                        color = if (controller.annotateMode) RemoteColors.PrimaryBlue else Color(0xDC24262B),
                    ) {
                        Row(
                            modifier = Modifier.padding(horizontal = 11.dp, vertical = 7.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(4.dp),
                        ) {
                            Icon(Icons.Rounded.Edit, contentDescription = "屏幕批注", tint = Color.White, modifier = Modifier.size(14.dp))
                            Text(if (controller.annotateMode) "关闭批注" else "批注", color = Color.White, fontSize = 12.sp, fontWeight = FontWeight.SemiBold)
                        }
                    }
                    if (controller.annotateMode) {
                        Surface(
                            onClick = {
                                annStrokes.clear()
                                currentStroke.clear()
                                annSentCount = 0
                                controller.nativeClient.clearAnnotations()
                            },
                            shape = CircleShape,
                            color = Color(0xDC24262B),
                        ) {
                            Row(
                                modifier = Modifier.padding(horizontal = 10.dp, vertical = 7.dp),
                                verticalAlignment = Alignment.CenterVertically,
                            ) {
                                Text("清除", color = Color.White, fontSize = 12.sp, fontWeight = FontWeight.SemiBold)
                            }
                        }
                    }
                }
            }

            if (!isInAndroidPip && !controller.isMobileTarget && (controller.toolbarCollapsed || controller.showKeyboard || controller.viewOnly) && !controller.showDrawer && !controller.showKeymapEditor && isConnected && hasFirstVideoFrame) {
                FloatingControlOrb(
                    isLandscape = controller.isLandscape,
                    avoidKeyboardBottom = controller.showKeyboard || imeVisible,
                    onExpandToolbar = {
                        if (controller.showKeyboard || imeVisible) {
                            dismissSoftKeyboard()
                            controller.showKeyboard = false
                            keyboardPanelHeightPx = 0
                            controller.toolbarCollapsed = false
                        } else if (controller.viewOnly) {
                            controller.showDrawer = true
                        } else if (controller.isLandscape) {
                            // In landscape collapsed floating-orb mode, tapping the orb expands BOTH
                            // the right toolbar rail and the action drawer simultaneously.
                            controller.toolbarCollapsed = false
                            controller.showDrawer = true
                        } else {
                            controller.toolbarCollapsed = false
                        }
                        bumpUiActivity()
                    },
                )
            }

            androidx.compose.animation.AnimatedVisibility(
                visible = controller.showDrawer,
                enter = fadeIn(tween(200)),
                exit = fadeOut(tween(180)),
                modifier = Modifier.fillMaxSize(),
            ) {
                Box(
                    modifier = Modifier
                        .fillMaxSize()
                        .background(if (controller.isLandscape) Color(0x4A000000) else Color(0x52000000))
                        .clickable(
                            interactionSource = remember { MutableInteractionSource() },
                            indication = null,
                        ) {
                            controller.showDrawer = false
                            bumpUiActivity()
                        }
                )
            }

            if (!controller.isLandscape) {
                val baseFrac = if (drawerExpanded && drawerCanExpand) 0.66f else 0.36f
                val rawDeltaFrac = -drawerDragDeltaPx / portraitStageHeightPx.coerceAtLeast(1).toFloat()
                val effectiveDeltaFrac = if (!drawerCanExpand && rawDeltaFrac > 0f) rawDeltaFrac * 0.22f else rawDeltaFrac
                val liveDrawerFrac = (baseFrac + effectiveDeltaFrac).coerceIn(0.22f, if (drawerCanExpand) 0.72f else 0.44f)
                val settledDrawerFrac by animateFloatAsState(
                    targetValue = baseFrac,
                    animationSpec = spring(dampingRatio = 0.88f, stiffness = Spring.StiffnessMedium),
                    label = "portrait_drawer_fraction",
                )
                val appliedDrawerFrac = if (drawerDragging) liveDrawerFrac else settledDrawerFrac

                androidx.compose.animation.AnimatedVisibility(
                    visible = controller.showDrawer,
                    enter = slideInVertically(
                        animationSpec = spring(dampingRatio = 0.86f, stiffness = Spring.StiffnessMediumLow),
                        initialOffsetY = { it },
                    ) + fadeIn(tween(200)),
                    exit = slideOutVertically(
                        animationSpec = tween(220),
                        targetOffsetY = { it },
                    ) + fadeOut(tween(180)),
                    modifier = Modifier.align(Alignment.BottomCenter),
                ) {
                    Surface(
                        modifier = Modifier
                            .fillMaxWidth()
                            .fillMaxHeight(appliedDrawerFrac),
                        shape = RoundedCornerShape(topStart = 22.dp, topEnd = 22.dp),
                        color = RemoteColors.SheetBg,
                        border = BorderStroke(0.6.dp, RemoteColors.BorderGlass),
                    ) {
                        Column(modifier = Modifier.fillMaxSize()) {
                            Box(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .height(26.dp)
                                    .pointerInput(drawerCanExpand, drawerExpanded, portraitStageHeightPx) {
                                        val expandThreshPx = with(density) { 28.dp.toPx() }
                                        val collapseThreshPx = with(density) { 34.dp.toPx() }
                                        val dismissThreshPx = with(density) { 30.dp.toPx() }
                                        val flingVelPx = with(density) { 10.dp.toPx() }
                                        val maxDragPx = with(density) { 260.dp.toPx() }
                                        var lastStepPx = 0f
                                        detectVerticalDragGestures(
                                            onDragStart = {
                                                drawerDragging = true
                                                drawerDragDeltaPx = 0f
                                                lastStepPx = 0f
                                            },
                                            onDragEnd = {
                                                val delta = drawerDragDeltaPx
                                                val currentH = portraitStageHeightPx.coerceAtLeast(1).toFloat()
                                                val endFrac = (baseFrac - delta / currentH)
                                                when {
                                                    drawerCanExpand && (delta < -expandThreshPx || lastStepPx < -flingVelPx || endFrac > 0.48f) -> {
                                                        drawerExpanded = true
                                                        triggerClickVibration(context, controller.keyClickHaptic)
                                                    }
                                                    delta > collapseThreshPx || lastStepPx > flingVelPx || (!drawerExpanded && delta > dismissThreshPx) -> {
                                                        if (drawerExpanded) {
                                                            drawerExpanded = false
                                                            triggerClickVibration(context, controller.keyClickHaptic)
                                                        } else {
                                                            controller.showDrawer = false
                                                            bumpUiActivity()
                                                        }
                                                    }
                                                }
                                                drawerDragging = false
                                                drawerDragDeltaPx = 0f
                                                lastStepPx = 0f
                                            },
                                            onDragCancel = {
                                                drawerDragging = false
                                                drawerDragDeltaPx = 0f
                                                lastStepPx = 0f
                                            },
                                        ) { _, dragAmount ->
                                            lastStepPx = dragAmount
                                            drawerDragDeltaPx = (drawerDragDeltaPx + dragAmount).coerceIn(-maxDragPx, maxDragPx)
                                        }
                                    }
                                    .clickable(
                                        interactionSource = remember { MutableInteractionSource() },
                                        indication = null,
                                    ) {
                                        if (drawerCanExpand) drawerExpanded = !drawerExpanded
                                    },
                                contentAlignment = Alignment.Center,
                            ) {
                                Box(
                                    modifier = Modifier
                                        .width(38.dp)
                                        .height(4.dp)
                                        .clip(CircleShape)
                                        .background(Color(0x55FFFFFF))
                                )
                            }

                            if (controller.isMobileTarget) {
                                MobileRemoteActionSheet(
                                    controller = controller,
                                    micActive = controller.micActive,
                                    onToggleSound = {
                                        controller.soundEnabled = !controller.soundEnabled
                                        onToggleAudioOutput(controller.soundEnabled)
                                    },
                                    onToggleMic = {
                                        controller.micActive = !controller.micActive
                                    },
                                    onOpenFiles = { controller.showFileTransferModal = true },
                                    onResetLocalZoom = {
                                        zoomScale = 1f
                                        panOffset = Offset.Zero
                                    },
                                    onExitRemote = onExit,
                                    onClose = {
                                        controller.showDrawer = false
                                        bumpUiActivity()
                                    },
                                    modifier = Modifier
                                        .fillMaxWidth()
                                        .weight(1f),
                                )
                            } else {
                                RemoteActionDrawerHost(
                                    controller = controller,
                                    keymapStore = keymapStore,
                                    onRotateScreen = ::toggleOrientation,
                                    onToggleSound = {
                                        controller.soundEnabled = !controller.soundEnabled
                                        onToggleAudioOutput(controller.soundEnabled)
                                    },
                                    onToggleRelayReconnect = onToggleRelayReconnect,
                                    onEnterPip = ::triggerPip,
                                    onExitRemote = onExit,
                                    onCloseDrawer = {
                                        controller.showDrawer = false
                                        bumpUiActivity()
                                    },
                                    onRequestExpand = {
                                        if (drawerCanExpand) drawerExpanded = true
                                    },
                                    onRouteCanExpandChanged = { canExpand ->
                                        drawerCanExpand = canExpand
                                        if (!canExpand) drawerExpanded = false
                                    },
                                    onAuthenticateSystemUnlock = ::runWithSystemUnlockAuth,
                                    modifier = Modifier
                                        .fillMaxWidth()
                                        .weight(1f),
                                )
                            }
                        }
                    }
                }
            } else {
                androidx.compose.animation.AnimatedVisibility(
                    visible = controller.showDrawer,
                    enter = slideInHorizontally(
                        animationSpec = spring(dampingRatio = 0.86f, stiffness = Spring.StiffnessMediumLow),
                        initialOffsetX = { it },
                    ) + fadeIn(tween(200)),
                    exit = slideOutHorizontally(
                        animationSpec = tween(220),
                        targetOffsetX = { it },
                    ) + fadeOut(tween(180)),
                    modifier = Modifier.align(Alignment.CenterEnd),
                ) {
                    if (controller.isMobileTarget) {
                        MobileRemoteActionSheet(
                            controller = controller,
                            micActive = controller.micActive,
                            onToggleSound = {
                                controller.soundEnabled = !controller.soundEnabled
                                onToggleAudioOutput(controller.soundEnabled)
                            },
                            onToggleMic = { controller.micActive = !controller.micActive },
                            onOpenFiles = { controller.showFileTransferModal = true },
                            onResetLocalZoom = {
                                zoomScale = 1f
                                panOffset = Offset.Zero
                            },
                            onExitRemote = onExit,
                            onClose = {
                                controller.showDrawer = false
                                bumpUiActivity()
                            },
                            modifier = Modifier
                                .fillMaxHeight()
                                .width(310.dp),
                        )
                    } else {
                        RemoteActionDrawerHost(
                            controller = controller,
                            keymapStore = keymapStore,
                            onRotateScreen = ::toggleOrientation,
                            onToggleSound = {
                                controller.soundEnabled = !controller.soundEnabled
                                onToggleAudioOutput(controller.soundEnabled)
                            },
                            onToggleRelayReconnect = onToggleRelayReconnect,
                            onEnterPip = ::triggerPip,
                            onExitRemote = onExit,
                            onCloseDrawer = {
                                controller.showDrawer = false
                                bumpUiActivity()
                            },
                            onAuthenticateSystemUnlock = ::runWithSystemUnlockAuth,
                            modifier = Modifier
                                .fillMaxHeight()
                                .width(292.dp),
                        )
                    }
                }
            }

            androidx.compose.animation.AnimatedVisibility(
                visible = !isInAndroidPip && !controller.viewOnly && controller.showKeyboard,
                enter = slideInVertically(
                    animationSpec = spring(dampingRatio = 0.88f, stiffness = Spring.StiffnessMediumLow),
                    initialOffsetY = { it },
                ) + fadeIn(tween(180)),
                exit = slideOutVertically(
                    animationSpec = tween(200),
                    targetOffsetY = { it },
                ) + fadeOut(tween(150)),
                modifier = Modifier
                    .align(Alignment.BottomCenter)
                    .onSizeChanged { keyboardPanelHeightPx = it.height },
            ) {
                TriModalKeyboardPanel(
                    controller = controller,
                    onClose = {
                        dismissSoftKeyboard()
                        controller.showKeyboard = false
                        keyboardPanelHeightPx = 0
                        bumpUiActivity()
                    },
                )
            }
        }

        // Zero-Drift Full Unpadded Stage Coordinate Frame for Floating Mouse Orbs & Keymap Runtime Overlay
        // (Exact same full-screen coordinate frame as KeymapEditorScreen — NEVER drifts when toolbars hide/show!)
        if (!isInAndroidPip &&
            !controller.isMobileTarget &&
            !controller.viewOnly &&
            isConnected &&
            hasFirstVideoFrame &&
            controller.inputMode == ControlInputMode.MOUSE_POINTER &&
            controller.showMouseButtons &&
            !controller.showDrawer &&
            !controller.showKeyboard &&
            !imeVisible &&
            occludedKeyboardPx <= 24 &&
            !controller.showKeymapEditor
        ) {
            FloatingMouseOrbsBar(
                controller = controller,
                isLandscape = controller.isLandscape,
                onButton = { btn, pressed ->
                    if (btn == 3) middleButtonHeld = pressed
                    if (!controller.viewOnly) {
                        if (pressed) controller.nativeClient.sendMouseAbs(cursorX, cursorY)
                        controller.nativeClient.sendMouseButton(btn, pressed)
                    }
                },
                onScroll = { dy ->
                    if (!controller.viewOnly) controller.nativeClient.sendMouseWheel(0, dy)
                },
            )
        }

        if (!controller.viewOnly &&
            !controller.isMobileTarget &&
            !controller.isPipMode &&
            !isInAndroidPip &&
            controller.keymapEnabled &&
            !controller.showDrawer &&
            !controller.showKeyboard &&
            !imeVisible &&
            occludedKeyboardPx <= 24 &&
            !controller.showKeymapEditor &&
            isConnected &&
            hasFirstVideoFrame
        ) {
            KeymapRuntimeOverlay(
                controller = controller,
                profile = keymapStore.activeProfile,
                onOpenKeyboard = {
                    controller.showDrawer = false
                    controller.showKeyboard = true
                },
            )
        }

        // Mobile-to-Mobile Floating Top HUD, Virtual Navigation Capsule & Lightweight Inline Text Bar
        if (!isInAndroidPip && controller.isMobileTarget && isConnected && hasFirstVideoFrame && !controller.showDrawer) {
            MobileRemoteTopHud(
                targetName = targetName,
                controller = controller,
                onExitLocalZoom = {
                    controller.mobileLocalZoomMode = false
                    zoomScale = 1f
                    panOffset = Offset.Zero
                },
                onOpenDrawer = {
                    controller.mobileTextBarOpen = false
                    controller.showDrawer = true
                },
                onExit = onExit,
                modifier = Modifier
                    .align(Alignment.TopCenter)
                    .then(safeMod),
            )

            if (controller.mobileTextBarOpen) {
                MobileInlineTextBar(
                    controller = controller,
                    onDismiss = {
                        dismissSoftKeyboard()
                        controller.mobileTextBarOpen = false
                    },
                    modifier = Modifier.align(Alignment.BottomCenter),
                )
            } else {
                MobileNavCapsuleBar(
                    controller = controller,
                    isLandscape = controller.isLandscape,
                    micActive = controller.micActive,
                    onToggleMic = { controller.micActive = !controller.micActive },
                    onOpenDrawer = { controller.showDrawer = true },
                    onOpenFiles = { controller.showFileTransferModal = true },
                    onClearAnnotations = { controller.nativeClient.clearAnnotations() },
                    onUserActivity = { uiActivityTick++ },
                    modifier = Modifier
                        .align(if (controller.isLandscape) Alignment.CenterEnd else Alignment.BottomCenter)
                        .then(safeMod)
                        .padding(
                            bottom = if (controller.isLandscape) 0.dp else 14.dp,
                            end = if (controller.isLandscape) 12.dp else 0.dp,
                        ),
                )
            }
        }

        androidx.compose.animation.AnimatedVisibility(
            visible = showActionBar && !controller.isLandscape,
            enter = slideInVertically(
                animationSpec = spring(dampingRatio = 0.86f, stiffness = Spring.StiffnessMediumLow),
                initialOffsetY = { it },
            ) + fadeIn(tween(180)),
            exit = slideOutVertically(
                animationSpec = tween(180),
                targetOffsetY = { it },
            ) + fadeOut(tween(150)),
            modifier = Modifier
                .align(Alignment.BottomCenter)
                .fillMaxWidth()
                .onSizeChanged { portraitBarHeightPx = it.height },
        ) {
            PortraitBottomActionBar(
                drawerOpen = controller.showDrawer,
                keyboardOpen = controller.showKeyboard,
                onExit = onExit,
                onExpandWindows = {
                    controller.triggerExpandAllWindows()
                    bumpUiActivity()
                },
                onShowDesktop = {
                    controller.triggerShowDesktop()
                    bumpUiActivity()
                },
                onToggleKeyboard = {
                    controller.showDrawer = false
                    if (controller.showKeyboard) {
                        dismissSoftKeyboard()
                        controller.showKeyboard = false
                        keyboardPanelHeightPx = 0
                    } else {
                        controller.showKeyboard = true
                    }
                    bumpUiActivity()
                },
                onToggleDrawer = {
                    dismissSoftKeyboard()
                    controller.showKeyboard = false
                    controller.showDrawer = !controller.showDrawer
                    bumpUiActivity()
                },
            )
        }
        androidx.compose.animation.AnimatedVisibility(
            visible = showActionBar && controller.isLandscape,
            enter = slideInHorizontally(
                animationSpec = spring(dampingRatio = 0.86f, stiffness = Spring.StiffnessMediumLow),
                initialOffsetX = { it },
            ) + fadeIn(tween(180)),
            exit = slideOutHorizontally(
                animationSpec = tween(180),
                targetOffsetX = { it },
            ) + fadeOut(tween(150)),
            modifier = Modifier
                .align(Alignment.CenterEnd)
                .fillMaxHeight()
                .onSizeChanged { landscapeRailWidthPx = it.width },
        ) {
            LandscapeRightActionRail(
                drawerOpen = controller.showDrawer,
                keyboardOpen = controller.showKeyboard,
                onExit = onExit,
                onToggleDrawer = {
                    dismissSoftKeyboard()
                    controller.showKeyboard = false
                    controller.showDrawer = !controller.showDrawer
                    bumpUiActivity()
                },
                onToggleKeyboard = {
                    controller.showDrawer = false
                    if (controller.showKeyboard) {
                        dismissSoftKeyboard()
                        controller.showKeyboard = false
                        keyboardPanelHeightPx = 0
                    } else {
                        controller.showKeyboard = true
                    }
                    bumpUiActivity()
                },
                onShowDesktop = {
                    controller.triggerShowDesktop()
                    bumpUiActivity()
                },
                onExpandWindows = {
                    controller.triggerExpandAllWindows()
                    bumpUiActivity()
                },
            )
        }

        // Note (Req 13): In Android PiP mode, the Activity itself IS the PiP window;
        // hiding all overlays lets the live H.264 video fill 100% of the PiP window cleanly!

        // Compact Top-Center Control Request Capsule ("C 想控制此设备")
        androidx.compose.animation.AnimatedVisibility(
            visible = controller.controlNudgeBanner != null,
            enter = slideInVertically(
                animationSpec = spring(dampingRatio = 0.85f, stiffness = Spring.StiffnessMediumLow),
                initialOffsetY = { -it },
            ) + fadeIn(tween(180)),
            exit = slideOutVertically(tween(180), targetOffsetY = { -it }) + fadeOut(tween(150)),
            modifier = Modifier
                .align(Alignment.TopCenter)
                .statusBarsPadding()
                .padding(top = 10.dp, start = 20.dp, end = 20.dp),
        ) {
            controller.controlNudgeBanner?.let { nudgeText ->
                Surface(
                    shape = CircleShape,
                    color = Color(0xEB161820),
                    border = BorderStroke(0.8.dp, Color(0x73FF9F0A)),
                    shadowElevation = 10.dp,
                ) {
                    Row(
                        modifier = Modifier.padding(start = 11.dp, end = 7.dp, top = 5.5.dp, bottom = 5.5.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        Box(
                            modifier = Modifier
                                .size(6.5.dp)
                                .clip(CircleShape)
                                .background(Color(0xFFFF9F0A))
                        )
                        Text(
                            text = nudgeText,
                            color = Color.White,
                            fontSize = 11.5.sp,
                            fontWeight = FontWeight.SemiBold,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                            modifier = Modifier.weight(1f, fill = false),
                        )
                        Surface(
                            onClick = {
                                controller.controlNudgeBanner = null
                                onExit()
                            },
                            shape = CircleShape,
                            color = Color(0xE6EF4444),
                        ) {
                            Text(
                                text = "断开远控",
                                color = Color.White,
                                fontSize = 11.sp,
                                fontWeight = FontWeight.SemiBold,
                                modifier = Modifier.padding(horizontal = 9.dp, vertical = 3.5.dp),
                            )
                        }
                        Box(
                            modifier = Modifier
                                .size(18.dp)
                                .clip(CircleShape)
                                .clickable { controller.controlNudgeBanner = null },
                            contentAlignment = Alignment.Center,
                        ) {
                            Icon(
                                Icons.Rounded.Close,
                                contentDescription = "关闭提示",
                                tint = Color(0xAAFFFFFF),
                                modifier = Modifier.size(11.dp),
                            )
                        }
                    }
                }
            }
        }

        // Unified Super-Resolution Switching Loading Pill (matches iOS / Windows / macOS)
        controller.superResLoadingLabel?.let { srMsg ->
            Surface(
                shape = CircleShape,
                color = Color(0xE014171E),
                border = BorderStroke(1.dp, RemoteColors.PrimaryBlue.copy(alpha = 0.72f)),
                modifier = Modifier
                    .align(Alignment.TopCenter)
                    .statusBarsPadding()
                    .padding(top = 14.dp, start = 20.dp, end = 20.dp),
            ) {
                Row(
                    modifier = Modifier.padding(horizontal = 14.dp, vertical = 8.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    CircularProgressIndicator(
                        color = Color.White,
                        strokeWidth = 2.dp,
                        modifier = Modifier.size(14.dp),
                    )
                    Text(
                        text = srMsg,
                        color = Color.White,
                        fontSize = 12.5.sp,
                        fontWeight = FontWeight.SemiBold,
                    )
                }
            }
        }

        controller.inlineToast?.let { msg ->
            Surface(
                shape = CircleShape,
                color = Color(0xDC16181D),
                border = BorderStroke(0.6.dp, RemoteColors.Divider),
                modifier = Modifier
                    .align(Alignment.BottomCenter)
                    .navigationBarsPadding()
                    .padding(bottom = 24.dp, start = 20.dp, end = 20.dp),
            ) {
                Text(
                    text = msg,
                    color = Color.White,
                    fontSize = 11.5.sp,
                    modifier = Modifier.padding(horizontal = 12.dp, vertical = 6.dp),
                )
            }
        }

        if (controller.showKeymapEditor) {
            KeymapEditorScreen(
                store = keymapStore,
                onDismiss = { controller.showKeymapEditor = false },
            )
        }

        if (controller.showGuideOverlay) {
            OnboardingGuideOverlay(
                step = controller.guideStep,
                onStepChange = { controller.guideStep = it },
                onDismiss = { controller.showGuideOverlay = false },
            )
        }

        if (controller.showFileTransferModal) {
            LightFileTransferModal(
                deviceName = targetName,
                hubWsUrl = hubWsUrl,
                targetId = targetId,
                forceRelay = controller.forceRelayBoost,
                controller = controller,
                onDismiss = { controller.showFileTransferModal = false },
            )
        }

        if (controller.showTerminalModal) {
            RemoteTerminalModal(
                hubWsUrl = hubWsUrl,
                targetId = targetId,
                forceRelay = controller.forceRelayBoost,
                controller = controller,
                onDismiss = { controller.showTerminalModal = false },
            )
        }

        if (controller.showPortForwardModal) {
            PortForwardModal(
                hubWsUrl = hubWsUrl,
                targetId = targetId,
                forceRelay = controller.forceRelayBoost,
                controller = controller,
                onDismiss = { controller.showPortForwardModal = false },
            )
        }
    }

    if (showExitConfirm) {
        AppleModalSheetDialog(
            onDismiss = { showExitConfirm = false },
            title = "退出远程控制？",
            subtitle = "将断开与「$targetName」的远程桌面连接。",
            darkTheme = true,
            primaryLabel = "退出远控",
            primaryDestructive = true,
            onPrimary = {
                showExitConfirm = false
                onExit()
            },
            secondaryLabel = "继续操控",
            onSecondary = { showExitConfirm = false },
        )
    }

    if (controller.authChallengeRequired) {
        AppleModalSheetDialog(
            onDismiss = {
                controller.authChallengeRequired = false
                onExit()
            },
            title = "需要远程协助验证码",
            subtitle = controller.authRejectedMessage ?: "被控电脑已开启协助验证码保护，请输入 6 位验证码完成加密鉴权。",
            darkTheme = true,
            dismissOnClickOutside = false,
            primaryLabel = "连接验证",
            primaryEnabled = assistCodeDraft.trim().isNotEmpty(),
            onPrimary = {
                val cleaned = assistCodeDraft.trim()
                if (cleaned.isNotEmpty()) {
                    controller.authRejectedMessage = null
                    controller.authChallengeRequired = false
                    controller.nativeClient.submitAssistCode(cleaned)
                }
            },
            secondaryLabel = "退出",
            onSecondary = {
                controller.authChallengeRequired = false
                onExit()
            },
        ) {
            AppleTextField(
                value = assistCodeDraft,
                onValueChange = { assistCodeDraft = it },
                placeholder = "输入被控电脑协助验证码",
                darkTheme = true,
            )
        }
    }
}

private fun triggerClickVibration(context: Context, enabled: Boolean) {
    RemoteHaptics.click(context, enabled)
}

@Composable
private fun RemoteVideoTouchStage(
    controller: RemoteSessionController,
    isConnected: Boolean,
    hasFirstVideoFrame: Boolean,
    statusText: String,
    videoAspect: Float,
    zoomScale: Float,
    panOffset: Offset,
    keyboardPanY: Float = 0f,
    cursorX: Float,
    cursorY: Float,
    onCursorMoved: (Float, Float) -> Unit,
    onZoomPanChanged: (Float, Offset) -> Unit,
    onDecoderAspectChanged: (Float) -> Unit,
    onSurfaceReady: (H264SurfaceDecoder) -> Unit,
    onSurfaceDestroyed: (H264SurfaceDecoder?) -> Unit,
    onFirstFrameRendered: () -> Unit,
    middleButtonHeld: Boolean = false,
    onReconnect: () -> Unit = {},
    onExit: () -> Unit,
) {
    val context = LocalContext.current
    val density = LocalDensity.current
    val haptics = LocalHapticFeedback.current
    val scope = rememberCoroutineScope()
    var localSize by remember { mutableStateOf(IntSize(1, 1)) }
    var activeDragSelect by remember { mutableStateOf(false) }
    var longPressProgress by remember { mutableFloatStateOf(0f) }
    val showVirtualArrow = !controller.viewOnly && !controller.isPipMode &&
        ((controller.inputMode == ControlInputMode.MOUSE_POINTER) || controller.virtualMouseInTouch)

    val curCursorX by rememberUpdatedState(cursorX)
    val curCursorY by rememberUpdatedState(cursorY)
    val curZoom by rememberUpdatedState(zoomScale)
    val curPan by rememberUpdatedState(panOffset)
    val curKeyboardPanY by rememberUpdatedState(keyboardPanY)
    val curAspect by rememberUpdatedState(videoAspect.coerceIn(0.3f, 4.0f))

    fun computeFittedVideoRect(size: IntSize, aspect: Float): FloatArray {
        val bw = size.width.coerceAtLeast(1).toFloat()
        val bh = size.height.coerceAtLeast(1).toFloat()
        val vidW: Float
        val vidH: Float
        if (bw / bh > aspect) {
            vidH = bh
            vidW = bh * aspect
        } else {
            vidW = bw
            vidH = bw / aspect
        }
        val vx0 = (bw - vidW) * 0.5f
        val vy0 = (bh - vidH) * 0.5f
        return floatArrayOf(vx0, vy0, vidW.coerceAtLeast(1f), vidH.coerceAtLeast(1f))
    }

    // 4dp corner-snap + 4..14dp smooth quadratic edge-reach so corners stay effortless to reach
    // without hijacking taps on edge tabs, close buttons, or scrollbars.
    fun ergonomicEdgeAxis(rel: Float, span: Float, hardSnap: Float, easeBand: Float): Float {
        if (span <= 1f) return 0.5f
        if (rel <= hardSnap) return 0f
        if (rel >= span - hardSnap) return 1f
        if (rel < easeBand) {
            val t = (rel - hardSnap) / (easeBand - hardSnap).coerceAtLeast(1f)
            return (t * t * (easeBand / span)).coerceIn(0f, 1f)
        }
        if (rel > span - easeBand) {
            val d = span - rel
            val t = (d - hardSnap) / (easeBand - hardSnap).coerceAtLeast(1f)
            return (1f - t * t * (easeBand / span)).coerceIn(0f, 1f)
        }
        return (rel / span).coerceIn(0f, 1f)
    }

    fun mapTouchToDesktop(pt: Offset): Pair<Float, Float> {
        val bw = localSize.width.coerceAtLeast(1).toFloat()
        val bh = localSize.height.coerceAtLeast(1).toFloat()
        val z = curZoom.coerceAtLeast(1f)
        val unzoomedX = (pt.x - bw * 0.5f - curPan.x) / z + bw * 0.5f
        val unzoomedY = (pt.y - bh * 0.5f - (curPan.y + curKeyboardPanY)) / z + bh * 0.5f
        val rect = computeFittedVideoRect(localSize, curAspect)
        val hardSnapPx = with(density) { 2.dp.toPx() } / z
        val easeBandPx = with(density) { 4.dp.toPx() } / z
        val relX = unzoomedX - rect[0]
        val relY = unzoomedY - rect[1]
        val nx = ergonomicEdgeAxis(relX, rect[2], hardSnapPx, easeBandPx)
        val ny = ergonomicEdgeAxis(relY, rect[3], hardSnapPx, easeBandPx)
        return nx to ny
    }

    fun clampPanOffset(pan: Offset, z: Float): Offset {
        if (z <= 1.01f) return Offset.Zero
        val bw = localSize.width.coerceAtLeast(1).toFloat()
        val bh = localSize.height.coerceAtLeast(1).toFloat()
        val rect = computeFittedVideoRect(localSize, curAspect)
        val maxX = ((rect[2] * z - bw) * 0.5f).coerceAtLeast(0f)
        val maxY = ((rect[3] * z - bh) * 0.5f).coerceAtLeast(0f)
        return Offset(pan.x.coerceIn(-maxX, maxX), pan.y.coerceIn(-maxY, maxY))
    }

    // Visible fitted video rectangle on screen: [visLeft, visTop, visRight, visBottom]
    fun computeVisibleVideoScreenBounds(size: IntSize, aspect: Float, z: Float, pan: Offset, kbPanY: Float): FloatArray {
        val bw = size.width.coerceAtLeast(1).toFloat()
        val bh = size.height.coerceAtLeast(1).toFloat()
        val rect = computeFittedVideoRect(size, aspect)
        val scale = z.coerceAtLeast(1f)
        val rawLeft = (rect[0] - bw * 0.5f) * scale + bw * 0.5f + pan.x
        val rawRight = (rect[0] + rect[2] - bw * 0.5f) * scale + bw * 0.5f + pan.x
        val rawTop = (rect[1] - bh * 0.5f) * scale + bh * 0.5f + pan.y + kbPanY
        val rawBottom = (rect[1] + rect[3] - bh * 0.5f) * scale + bh * 0.5f + pan.y + kbPanY
        val visLeft = rawLeft.coerceIn(0f, bw)
        val visRight = rawRight.coerceIn(visLeft, bw)
        val visTop = rawTop.coerceIn(0f, bh)
        val visBottom = rawBottom.coerceIn(visTop, bh)
        return floatArrayOf(visLeft, visTop, visRight, visBottom)
    }

    // Strictly clamp normalized desktop cursor into visible video bounds when zoomed so it NEVER escapes into black bars
    fun clampCursorToVisibleDesktop(nx: Float, ny: Float, z: Float, pan: Offset, kbPanY: Float): Pair<Float, Float> {
        val cnx = nx.coerceIn(0f, 1f)
        val cny = ny.coerceIn(0f, 1f)
        if (z <= 1.01f || localSize.width <= 1 || localSize.height <= 1) return cnx to cny
        val bw = localSize.width.toFloat()
        val bh = localSize.height.toFloat()
        val rect = computeFittedVideoRect(localSize, curAspect)
        val vis = computeVisibleVideoScreenBounds(localSize, curAspect, z, pan, kbPanY)
        val minNx = ((((vis[0] - bw * 0.5f - pan.x) / z + bw * 0.5f) - rect[0]) / rect[2]).coerceIn(0f, 1f)
        val maxNx = ((((vis[2] - bw * 0.5f - pan.x) / z + bw * 0.5f) - rect[0]) / rect[2]).coerceIn(minNx, 1f)
        val minNy = ((((vis[1] - bh * 0.5f - pan.y - kbPanY) / z + bh * 0.5f) - rect[1]) / rect[3]).coerceIn(0f, 1f)
        val maxNy = ((((vis[3] - bh * 0.5f - pan.y - kbPanY) / z + bh * 0.5f) - rect[1]) / rect[3]).coerceIn(minNy, 1f)
        return cnx.coerceIn(minNx, maxNx) to cny.coerceIn(minNy, maxNy)
    }

    // Re-clamp panOffset & zoomed cursor immediately whenever stage size, video aspect, or zoom changes
    LaunchedEffect(localSize, curAspect, zoomScale) {
        if (localSize.width > 1 && localSize.height > 1) {
            val clampedPan = clampPanOffset(curPan, zoomScale)
            if (hypot(clampedPan.x - curPan.x, clampedPan.y - curPan.y) > 0.5f) {
                onZoomPanChanged(if (zoomScale <= 1.01f) 1f else zoomScale, clampedPan)
            }
            if (zoomScale > 1.01f) {
                val (cnx, cny) = clampCursorToVisibleDesktop(curCursorX, curCursorY, zoomScale, clampedPan, curKeyboardPanY)
                if (abs(cnx - curCursorX) > 0.0005f || abs(cny - curCursorY) > 0.0005f) {
                    onCursorMoved(cnx, cny)
                }
            }
        }
    }

    // Resilient rubber-band elastic velocity physics for zoomed edge-panning (>1.01x).
    // Never shifts cursorNorm along with panOffset so screenX/Y naturally glides out of the
    // edge band when the user stops pushing (eliminating magnetic edge lock).
    var fingerActiveOnStage by remember { mutableStateOf(false) }
    var panVelX by remember { mutableFloatStateOf(0f) }
    var panVelY by remember { mutableFloatStateOf(0f) }
    var edgeCoastActive by remember { mutableStateOf(false) }

    LaunchedEffect(zoomScale > 1.01f && !controller.viewOnly && (fingerActiveOnStage || edgeCoastActive)) {
        if (zoomScale <= 1.01f || controller.viewOnly || (!fingerActiveOnStage && !edgeCoastActive)) {
            panVelX = 0f
            panVelY = 0f
            edgeCoastActive = false
            return@LaunchedEffect
        }
        var prevNanos = 0L
        var livePan = curPan
        while (isActive && curZoom > 1.01f && !controller.viewOnly) {
            withFrameNanos { frameNanos ->
                val dt = if (prevNanos == 0L) 0.016f else ((frameNanos - prevNanos) / 1_000_000_000f).coerceIn(0.001f, 0.05f)
                prevNanos = frameNanos
                val z = curZoom
                if (z <= 1.01f || controller.viewOnly) {
                    panVelX = 0f
                    panVelY = 0f
                    edgeCoastActive = false
                    return@withFrameNanos
                }
                // Sync if external gesture (pinch/two-finger pan) moved panOffset
                if (panVelX == 0f && panVelY == 0f) {
                    livePan = curPan
                }
                val bw = localSize.width.coerceAtLeast(1).toFloat()
                val bh = localSize.height.coerceAtLeast(1).toFloat()
                val rect = computeFittedVideoRect(localSize, curAspect)
                val vis = computeVisibleVideoScreenBounds(localSize, curAspect, z, livePan, curKeyboardPanY)
                val baseX = rect[0] + curCursorX * rect[2]
                val baseY = rect[1] + curCursorY * rect[3]
                val sx = ((baseX - bw * 0.5f) * z + bw * 0.5f + livePan.x).coerceIn(vis[0], vis[2])
                val sy = ((baseY - bh * 0.5f) * z + bh * 0.5f + livePan.y + curKeyboardPanY).coerceIn(vis[1], vis[3])
                val marginX = (bw * 0.08f).coerceIn(with(density) { 28.dp.toPx() }, with(density) { 54.dp.toPx() })
                val marginY = (bh * 0.08f).coerceIn(with(density) { 28.dp.toPx() }, with(density) { 54.dp.toPx() })
                val zoomBoost = (0.85f + 0.35f * z).coerceIn(1f, 2.1f)

                fun elasticTargetVelPx(depthNorm: Float): Float {
                    val u = depthNorm.coerceIn(0f, 1f)
                    val speedDp = (420f + 1130f * u.pow(0.85f)) * zoomBoost
                    return with(density) { speedDp.dp.toPx() }
                }

                var targetVelX = 0f
                var targetVelY = 0f
                if (fingerActiveOnStage) {
                    // Only pan along axes where zoomed video extends past the visible edge
                    val maxPanX = ((rect[2] * z - bw) * 0.5f).coerceAtLeast(0f)
                    val maxPanY = ((rect[3] * z - bh) * 0.5f).coerceAtLeast(0f)
                    val canPanLeft = vis[0] <= 1f && livePan.x < (maxPanX - 0.5f)
                    val canPanRight = vis[2] >= bw - 1f && livePan.x > -(maxPanX - 0.5f)
                    val canPanTop = vis[1] <= 1f && livePan.y < (maxPanY - 0.5f)
                    val canPanBottom = vis[3] >= bh - 1f && livePan.y > -(maxPanY - 0.5f)
                    if (canPanLeft && sx < vis[0] + marginX) {
                        targetVelX = elasticTargetVelPx((vis[0] + marginX - sx) / marginX.coerceAtLeast(1f))
                    } else if (canPanRight && sx > vis[2] - marginX) {
                        targetVelX = -elasticTargetVelPx((sx - (vis[2] - marginX)) / marginX.coerceAtLeast(1f))
                    }
                    if (canPanTop && sy < vis[1] + marginY) {
                        targetVelY = elasticTargetVelPx((vis[1] + marginY - sy) / marginY.coerceAtLeast(1f))
                    } else if (canPanBottom && sy > vis[3] - marginY) {
                        targetVelY = -elasticTargetVelPx((sy - (vis[3] - marginY)) / marginY.coerceAtLeast(1f))
                    }
                }

                // Taut rubber-band pull-in when inside edge band; silky elastic coast-to-stop when outside
                val pullAlpha = (1f - exp(-dt * 16f)).coerceIn(0f, 1f)
                val coastDecay = exp(-dt * 14f)
                panVelX = if (targetVelX != 0f) {
                    panVelX + (targetVelX - panVelX) * pullAlpha
                } else {
                    val v = panVelX * coastDecay
                    if (abs(v) < 8f) 0f else v
                }
                panVelY = if (targetVelY != 0f) {
                    panVelY + (targetVelY - panVelY) * pullAlpha
                } else {
                    val v = panVelY * coastDecay
                    if (abs(v) < 8f) 0f else v
                }

                val hasVel = (panVelX != 0f || panVelY != 0f)
                if (!hasVel) {
                    if (!fingerActiveOnStage) {
                        edgeCoastActive = false
                    }
                    return@withFrameNanos
                }
                edgeCoastActive = true
                val rawNextPan = Offset(livePan.x + panVelX * dt, livePan.y + panVelY * dt)
                val nextPan = clampPanOffset(rawNextPan, z)
                val dPanX = nextPan.x - livePan.x
                val dPanY = nextPan.y - livePan.y
                if (hypot(dPanX, dPanY) > 0.2f) {
                    livePan = nextPan
                    onZoomPanChanged(z, nextPan)
                } else {
                    if (targetVelX == 0f || abs(rawNextPan.x - nextPan.x) > 0.5f) panVelX = 0f
                    if (targetVelY == 0f || abs(rawNextPan.y - nextPan.y) > 0.5f) panVelY = 0f
                    if (panVelX == 0f && panVelY == 0f && !fingerActiveOnStage) {
                        edgeCoastActive = false
                    }
                }
            }
            if (!fingerActiveOnStage && !edgeCoastActive) break
        }
    }

    val fitted = computeFittedVideoRect(localSize, videoAspect.coerceIn(0.3f, 4.0f))

    Box(
        modifier = Modifier
            .fillMaxSize()
            .clipToBounds()
            .onSizeChanged { localSize = it }
            .systemGestureExclusion { coords ->
                // Android enforces a strict 200dp vertical cap per edge; anchor a 196dp exclusion zone
                // over the primary middle/lower remote control band so OS never truncates it.
                val w = coords.size.width.toFloat()
                val h = coords.size.height.toFloat()
                val edge = with(density) { 26.dp.toPx() }.coerceAtMost(w * 0.14f)
                val bandH = with(density) { 196.dp.toPx() }.coerceAtMost(h * 0.85f)
                val top = ((h - bandH) * 0.62f).coerceIn(0f, (h - bandH).coerceAtLeast(0f))
                Rect(0f, top, edge, (top + bandH).coerceAtMost(h))
            }
            .systemGestureExclusion { coords ->
                val w = coords.size.width.toFloat()
                val h = coords.size.height.toFloat()
                val edge = with(density) { 26.dp.toPx() }.coerceAtMost(w * 0.14f)
                val bandH = with(density) { 196.dp.toPx() }.coerceAtMost(h * 0.85f)
                val top = ((h - bandH) * 0.62f).coerceIn(0f, (h - bandH).coerceAtLeast(0f))
                Rect((w - edge).coerceAtLeast(0f), top, w, (top + bandH).coerceAtMost(h))
            }
            .pointerInput(
                controller.inputMode,
                controller.viewOnly,
                controller.pinchZoomEnabled,
                controller.tabletTouchMode,
                controller.fullscreenWindowGuideActive,
            ) {
                val tapSlopPx = with(density) { 7.dp.toPx() }
                val longPressSlopPx = with(density) { 12.dp.toPx() }
                val twoFingerTapSlopPx = with(density) { 10.dp.toPx() }
                val twoFingerScrollDeadzonePx = with(density) { 12.dp.toPx() }
                val scrollStepPx = with(density) { 9.5.dp.toPx() }
                val doubleTapDragSlopPx = with(density) { 10.dp.toPx() }
                val doubleTapDistPx = with(density) { 24.dp.toPx() }
                val contaminationSlopPx = with(density) { 8.dp.toPx() }
                val tremorDeadzonePx = with(density) { 0.35.dp.toPx() }
                val tremorGuardSpanPx = with(density) { 3.5.dp.toPx() }
                var lastTapUpMs = 0L
                var lastTapUpPos = Offset.Unspecified
                var scrollInertiaJob: Job? = null
                awaitEachGesture {
                    val down = awaitFirstDown(requireUnconsumed = false)
                    controller.canvasExtraTouchActive.value = true
                    // Do not engage edge-pan on initial touch-down so tapping near screen edges never drifts
                    fingerActiveOnStage = false
                    panVelX = 0f
                    panVelY = 0f
                    edgeCoastActive = false
                    scrollInertiaJob?.cancel()
                    scrollInertiaJob = null
                    val downPos = down.position
                    val downTime = System.currentTimeMillis()
                    val firstTouchDownMs = downTime
                    var prevPos = downPos
                    var prevMoveTimeMs = downTime
                    var movedTotalPx = 0f
                    var maxDispFromDownPx = 0f
                    var smoothedVelDp = 0f
                    var gestureCancelled = false
                    var gestureContaminated = false
                    var multiTouch = false
                    var maxTouchCount = 1
                    var multiTouchSyncDeltaMs = 0L
                    var twoFingerMovedPx = 0f
                    var twoFingerZoomAccum = 1f
                    var twoFingerMode = 0 // 0=undecided, 1=pinch, 2=scrollOrPan
                    var twoFingerScrollUnlocked = false
                    var scrollAccumX = 0f
                    var scrollAccumY = 0f
                    var scrollVelX = 0f
                    var scrollVelY = 0f
                    var lastScrollTsMs = downTime
                    var longPressFired = false
                    var dragButtonHeld = false
                    var activePointerCount = 1
                    var liveCursorX = curCursorX
                    var liveCursorY = curCursorY
                    var tapAnchorX = curCursorX
                    var tapAnchorY = curCursorY
                    val isTabletDirectTouch =
                        controller.inputMode == ControlInputMode.TOUCH && controller.tabletTouchMode
                    // Spatially-validated double-tap-and-hold drag in both Touch & Virtual Mouse modes
                    val isPotentialDoubleTapDrag = !isTabletDirectTouch &&
                        lastTapUpPos != Offset.Unspecified &&
                        (downTime - lastTapUpMs) <= 260L &&
                        (downPos - lastTapUpPos).getDistance() <= doubleTapDistPx

                    if (!controller.viewOnly && controller.inputMode == ControlInputMode.TOUCH) {
                        val (nx, ny) = mapTouchToDesktop(downPos)
                        liveCursorX = nx
                        liveCursorY = ny
                        tapAnchorX = nx
                        tapAnchorY = ny
                        onCursorMoved(nx, ny)
                        controller.nativeClient.sendMouseAbs(nx, ny)
                        if (controller.tabletTouchMode) {
                            dragButtonHeld = true
                            controller.nativeClient.sendMouseButton(1, true)
                        }
                    }

                    // Single-finger stationary long-press holds Left Mouse Button for drag/select
                    // with an animated radial press ring from 180ms -> 460ms (12dp tolerance).
                    var longPressJob: Job? = null
                    longPressProgress = 0f
                    if (!controller.viewOnly && !isTabletDirectTouch) {
                        longPressJob = scope.launch {
                            delay(180L)
                            val holdStart = System.currentTimeMillis()
                            val rampDur = 280L // 180ms + 280ms = 460ms total
                            while (true) {
                                if (
                                    multiTouch ||
                                    dragButtonHeld ||
                                    controller.viewOnly ||
                                    activePointerCount != 1 ||
                                    maxDispFromDownPx >= longPressSlopPx ||
                                    movedTotalPx >= longPressSlopPx
                                ) {
                                    longPressProgress = 0f
                                    return@launch
                                }
                                val elapsed = System.currentTimeMillis() - holdStart
                                longPressProgress = (elapsed.toFloat() / rampDur.toFloat()).coerceIn(0f, 1f)
                                if (elapsed >= rampDur) break
                                delay(16L)
                            }
                            if (
                                !multiTouch &&
                                !dragButtonHeld &&
                                !controller.viewOnly &&
                                activePointerCount == 1 &&
                                maxDispFromDownPx < longPressSlopPx &&
                                movedTotalPx < longPressSlopPx
                            ) {
                                longPressProgress = 0f
                                longPressFired = true
                                dragButtonHeld = true
                                activeDragSelect = true
                                haptics.performHapticFeedback(HapticFeedbackType.LongPress)
                                controller.nativeClient.sendMouseAbs(liveCursorX, liveCursorY)
                                controller.nativeClient.sendMouseButton(1, true)
                            } else {
                                longPressProgress = 0f
                            }
                        }
                    }

                    try {
                        while (true) {
                            val event = awaitPointerEvent()
                            val active = event.changes.filter { it.pressed }
                            activePointerCount = active.size
                            if (active.isEmpty()) {
                                // Guard against OS edge-back / notification-shade cancellation firing a bogus click
                                if (event.changes.none { it.changedToUp() }) {
                                    gestureCancelled = true
                                }
                                break
                            }

                            if (active.size >= 2) {
                                if (!multiTouch && maxDispFromDownPx >= contaminationSlopPx) {
                                    gestureContaminated = true
                                }
                                if (active.size > maxTouchCount) {
                                    multiTouchSyncDeltaMs = maxOf(
                                        multiTouchSyncDeltaMs,
                                        System.currentTimeMillis() - firstTouchDownMs,
                                    )
                                    maxTouchCount = active.size
                                }
                                multiTouch = true
                                fingerActiveOnStage = false
                                panVelX = 0f
                                panVelY = 0f
                                edgeCoastActive = false
                                longPressJob?.cancel()
                                longPressProgress = 0f
                                if (dragButtonHeld) {
                                    dragButtonHeld = false
                                    activeDragSelect = false
                                    controller.nativeClient.sendMouseButton(1, false)
                                }

                                val zoomChange = event.calculateZoom()
                                val panChange = event.calculatePan()
                                val centroid = event.calculateCentroid(useCurrent = true)
                                twoFingerMovedPx += hypot(panChange.x, panChange.y)
                                twoFingerZoomAccum *= zoomChange
                                if (twoFingerMode == 0) {
                                    if (controller.pinchZoomEnabled && abs(twoFingerZoomAccum - 1f) >= 0.10f) {
                                        twoFingerMode = 1
                                    } else if (twoFingerMovedPx >= twoFingerScrollDeadzonePx) {
                                        twoFingerMode = 2
                                    }
                                }

                                if (controller.pinchZoomEnabled && twoFingerMode == 1) {
                                    val rawZ = (curZoom * zoomChange).coerceIn(1f, 5f)
                                    val clampedZ = if (rawZ < 1.03f) 1f else rawZ
                                    val nextPan = if (clampedZ <= 1f) {
                                        Offset.Zero
                                    } else {
                                        val ratio = clampedZ / curZoom.coerceAtLeast(1f)
                                        val cx = localSize.width * 0.5f
                                        val cy = localSize.height * 0.5f
                                        val anchorX = if (centroid != Offset.Unspecified) centroid.x - cx else 0f
                                        val anchorY = if (centroid != Offset.Unspecified) centroid.y - cy else 0f
                                        val focused = Offset(
                                            x = anchorX * (1f - ratio) + curPan.x * ratio + panChange.x,
                                            y = anchorY * (1f - ratio) + curPan.y * ratio + panChange.y,
                                        )
                                        clampPanOffset(focused, clampedZ)
                                    }
                                    panVelX = 0f
                                    panVelY = 0f
                                    edgeCoastActive = false
                                    onZoomPanChanged(clampedZ, nextPan)
                                    if (clampedZ > 1.01f) {
                                        val (cnx, cny) = clampCursorToVisibleDesktop(curCursorX, curCursorY, clampedZ, nextPan, curKeyboardPanY)
                                        liveCursorX = cnx
                                        liveCursorY = cny
                                        onCursorMoved(cnx, cny)
                                    }
                                } else if (controller.pinchZoomEnabled && curZoom > 1.02f && twoFingerMode == 2) {
                                    val nextPan = clampPanOffset(curPan + panChange, curZoom)
                                    panVelX = 0f
                                    panVelY = 0f
                                    edgeCoastActive = false
                                    onZoomPanChanged(curZoom, nextPan)
                                    val (cnx, cny) = clampCursorToVisibleDesktop(curCursorX, curCursorY, curZoom, nextPan, curKeyboardPanY)
                                    liveCursorX = cnx
                                    liveCursorY = cny
                                    onCursorMoved(cnx, cny)
                                } else if (!controller.viewOnly && twoFingerMode == 2) {
                                    twoFingerScrollUnlocked = true
                                    val nowMs = System.currentTimeMillis()
                                    val dtS = ((nowMs - lastScrollTsMs).coerceIn(4L, 60L)) / 1000f
                                    lastScrollTsMs = nowMs
                                    // Ergonomic 2.2:1 dominant-axis lock suppresses lateral wobble during vertical scroll
                                    var stepX = panChange.x
                                    var stepY = panChange.y
                                    if (abs(stepY) > abs(stepX) * 2.2f) {
                                        stepX = 0f
                                    } else if (abs(stepX) > abs(stepY) * 2.2f) {
                                        stepY = 0f
                                    }
                                    scrollVelX = scrollVelX * 0.45f + (stepX / dtS) * 0.55f
                                    scrollVelY = scrollVelY * 0.45f + (stepY / dtS) * 0.55f
                                    scrollAccumX += stepX
                                    scrollAccumY += stepY
                                    var wx = 0
                                    var wy = 0
                                    if (abs(scrollAccumY) >= scrollStepPx) {
                                        val ticks = (scrollAccumY / scrollStepPx).toInt()
                                        wy = ticks * 20
                                        scrollAccumY -= ticks * scrollStepPx
                                    }
                                    if (abs(scrollAccumX) >= scrollStepPx) {
                                        val ticks = (scrollAccumX / scrollStepPx).toInt()
                                        wx = -ticks * 20
                                        scrollAccumX -= ticks * scrollStepPx
                                    }
                                    if (wx != 0 || wy != 0) {
                                        controller.nativeClient.sendMouseWheel(wx, wy)
                                    }
                                }
                                active.forEach { it.consume() }
                            } else if (!multiTouch && !controller.viewOnly) {
                                val cur = active[0].position
                                val nowMoveMs = System.currentTimeMillis()
                                val dtSec = ((nowMoveMs - prevMoveTimeMs).coerceIn(4L, 50L)) / 1000f
                                prevMoveTimeMs = nowMoveMs
                                val dx = cur.x - prevPos.x
                                val dy = cur.y - prevPos.y
                                val stepPx = hypot(dx, dy)
                                maxDispFromDownPx = maxOf(maxDispFromDownPx, (cur - downPos).getDistance())
                                if (maxDispFromDownPx >= longPressSlopPx) {
                                    longPressJob?.cancel()
                                    longPressProgress = 0f
                                }
                                // Stationary sub-pixel tremor deadzone prevents pointer drift while aiming or lifting off
                                if (movedTotalPx < tremorGuardSpanPx && maxDispFromDownPx < tremorGuardSpanPx && stepPx < tremorDeadzonePx) {
                                    active[0].consume()
                                    continue
                                }
                                movedTotalPx += stepPx
                                if (maxDispFromDownPx >= contaminationSlopPx) {
                                    gestureContaminated = true
                                }
                                prevPos = cur
                                if (maxDispFromDownPx >= longPressSlopPx || movedTotalPx >= longPressSlopPx) {
                                    longPressJob?.cancel()
                                    longPressProgress = 0f
                                }
                                // Engage edge-pan only after actual finger movement, and immediately cancel
                                // opposing edge velocity when the user pulls back inward away from the edge.
                                fingerActiveOnStage = true
                                if ((dx < -0.5f && panVelX < 0f) || (dx > 0.5f && panVelX > 0f)) {
                                    panVelX = 0f
                                }
                                if ((dy < -0.5f && panVelY < 0f) || (dy > 0.5f && panVelY > 0f)) {
                                    panVelY = 0f
                                }

                                if (controller.inputMode == ControlInputMode.MOUSE_POINTER) {
                                    if (isPotentialDoubleTapDrag && !dragButtonHeld && maxDispFromDownPx >= doubleTapDragSlopPx) {
                                        dragButtonHeld = true
                                        activeDragSelect = true
                                        RemoteHaptics.medium(context, controller.keyClickHaptic)
                                        controller.nativeClient.sendMouseAbs(tapAnchorX, tapAnchorY)
                                        controller.nativeClient.sendMouseButton(1, true)
                                    }
                                    val rect = computeFittedVideoRect(localSize, curAspect)
                                    // EMA-smoothed 3-zone natural trackpad S-curve:
                                    // Precision (<45 dp/s): 0.70x..1.0x | Natural (45..240): 1.0x..1.38x | Fast flick (>240): up to 2.55x
                                    val stepDp = stepPx / density.density.coerceAtLeast(1f)
                                    val rawVel = stepDp / dtSec
                                    smoothedVelDp = if (smoothedVelDp == 0f) rawVel else (smoothedVelDp * 0.52f + rawVel * 0.48f)
                                    val accel = if (controller.smartMouseEnabled) {
                                        when {
                                            smoothedVelDp < 45f -> 0.70f + (smoothedVelDp / 45f) * 0.30f
                                            smoothedVelDp < 240f -> 1f + ((smoothedVelDp - 45f) / 195f) * 0.38f
                                            else -> 1.38f + min(1.17f, (smoothedVelDp - 240f) / 520f)
                                        }
                                    } else {
                                        1f
                                    }
                                    val gain = controller.pointerSpeed * accel
                                    val refSpan = (kotlin.math.sqrt(rect[2] * rect[3]) * curZoom).coerceAtLeast(160f)
                                    val sqrtAspect = kotlin.math.sqrt(curAspect)
                                    val relDx = (dx / (refSpan * sqrtAspect)) * 1.12f
                                    val relDy = dy / (refSpan / sqrtAspect)
                                    val (nx, ny) = clampCursorToVisibleDesktop(
                                        (liveCursorX + relDx * gain).coerceIn(0f, 1f),
                                        (liveCursorY + relDy * gain).coerceIn(0f, 1f),
                                        curZoom,
                                        curPan,
                                        curKeyboardPanY,
                                    )
                                    liveCursorX = nx
                                    liveCursorY = ny
                                    onCursorMoved(nx, ny)
                                    controller.nativeClient.sendMouseAbs(nx, ny)
                                } else {
                                    if (isPotentialDoubleTapDrag && !dragButtonHeld && maxDispFromDownPx >= doubleTapDragSlopPx) {
                                        dragButtonHeld = true
                                        activeDragSelect = true
                                        RemoteHaptics.medium(context, controller.keyClickHaptic)
                                        controller.nativeClient.sendMouseAbs(tapAnchorX, tapAnchorY)
                                        controller.nativeClient.sendMouseButton(1, true)
                                    }
                                    val (rawNx, rawNy) = mapTouchToDesktop(cur)
                                    val (nx, ny) = clampCursorToVisibleDesktop(rawNx, rawNy, curZoom, curPan, curKeyboardPanY)
                                    liveCursorX = nx
                                    liveCursorY = ny
                                    onCursorMoved(nx, ny)
                                    controller.nativeClient.sendMouseAbs(nx, ny)
                                }
                                active[0].consume()
                            }
                        }

                        longPressJob?.cancel()
                        val totalDur = System.currentTimeMillis() - downTime
                        val cleanMultiTap = multiTouch &&
                            !gestureContaminated &&
                            multiTouchSyncDeltaMs <= 120L &&
                            twoFingerMode == 0 &&
                            !twoFingerScrollUnlocked &&
                            abs(twoFingerZoomAccum - 1f) < 0.04f &&
                            twoFingerMovedPx < twoFingerTapSlopPx &&
                            totalDur <= 260L &&
                            !controller.viewOnly

                        if (dragButtonHeld) {
                            dragButtonHeld = false
                            activeDragSelect = false
                            controller.nativeClient.sendMouseButton(1, false)
                        } else if (gestureCancelled) {
                            // System gesture / edge-back cancellation: never emit click
                        } else if (cleanMultiTap && maxTouchCount == 3) {
                            // 3-finger tap -> Middle Click
                            val cx = liveCursorX
                            val cy = liveCursorY
                            RemoteHaptics.click(context, controller.keyClickHaptic)
                            scope.launch {
                                controller.nativeClient.sendMouseAbs(cx, cy)
                                controller.nativeClient.sendMouseButton(3, true)
                                delay(20L)
                                controller.nativeClient.sendMouseButton(3, false)
                            }
                        } else if (cleanMultiTap && maxTouchCount == 2) {
                            // 2-finger tap -> Right Click
                            val cx = liveCursorX
                            val cy = liveCursorY
                            RemoteHaptics.click(context, controller.keyClickHaptic)
                            scope.launch {
                                controller.nativeClient.sendMouseAbs(cx, cy)
                                controller.nativeClient.sendMouseButton(2, true)
                                delay(20L)
                                controller.nativeClient.sendMouseButton(2, false)
                            }
                        } else if (multiTouch && twoFingerScrollUnlocked && twoFingerMode == 2 && !controller.viewOnly && (!controller.pinchZoomEnabled || curZoom <= 1.02f)) {
                            // Controlled inertial scroll decay on release
                            var vx = scrollVelX * 0.016f
                            var vy = scrollVelY * 0.016f
                            val minStartPx = with(density) { 3.2.dp.toPx() }
                            if (hypot(vx, vy) >= minStartPx) {
                                scrollInertiaJob = scope.launch {
                                    var accX = 0f
                                    var accY = 0f
                                    repeat(32) {
                                        delay(16L)
                                        vx *= 0.86f
                                        vy *= 0.86f
                                        if (hypot(vx, vy) < 0.6f) return@launch
                                        accX += vx
                                        accY += vy
                                        var wx = 0
                                        var wy = 0
                                        if (abs(accY) >= scrollStepPx) {
                                            val ticks = (accY / scrollStepPx).toInt()
                                            wy = ticks * 20
                                            accY -= ticks * scrollStepPx
                                        }
                                        if (abs(accX) >= scrollStepPx) {
                                            val ticks = (accX / scrollStepPx).toInt()
                                            wx = -ticks * 20
                                            accX -= ticks * scrollStepPx
                                        }
                                        if (wx != 0 || wy != 0) {
                                            controller.nativeClient.sendMouseWheel(wx, wy)
                                        }
                                    }
                                }
                            }
                        } else if (!multiTouch && !longPressFired && maxDispFromDownPx < tapSlopPx && totalDur <= 210L && !controller.viewOnly) {
                            // Crisp single-tap Left Click only when finger stayed within 7dp & <=210ms (never after nudge!)
                            liveCursorX = tapAnchorX
                            liveCursorY = tapAnchorY
                            onCursorMoved(tapAnchorX, tapAnchorY)
                            val cx = tapAnchorX
                            val cy = tapAnchorY
                            scope.launch {
                                controller.nativeClient.sendMouseAbs(cx, cy)
                                controller.nativeClient.sendMouseButton(1, true)
                                delay(14L)
                                controller.nativeClient.sendMouseButton(1, false)
                            }
                            lastTapUpMs = System.currentTimeMillis()
                            lastTapUpPos = downPos
                            if (controller.fullscreenWindowGuideActive) {
                                controller.sendChord(0x12, 0x0D)
                                controller.fullscreenWindowGuideActive = false
                            }
                        }
                    } finally {
                        controller.canvasExtraTouchActive.value = false
                        fingerActiveOnStage = false
                        longPressJob?.cancel()
                        longPressProgress = 0f
                        activeDragSelect = false
                        if (dragButtonHeld) {
                            controller.nativeClient.sendMouseButton(1, false)
                        }
                    }
                }
            },
    ) {
        // Aspect-ratio-fitted H.264 MediaCodec TextureView:
        // Renders directly inside the Compose GPU texture tree (zero SurfaceFlinger hole-punching black screen
        // under Compose graphicsLayer/AnimatedContent, zero 1x1 initial layout stall, seamless PiP & rotation!).
        val latestOnSurfaceReady by rememberUpdatedState(onSurfaceReady)
        val latestOnSurfaceDestroyed by rememberUpdatedState(onSurfaceDestroyed)
        val latestOnFirstFrameRendered by rememberUpdatedState(onFirstFrameRendered)
        val latestOnDecoderAspectChanged by rememberUpdatedState(onDecoderAspectChanged)

        BoxWithConstraints(
            modifier = Modifier
                .fillMaxSize()
                .clipToBounds()
                .graphicsLayer {
                    scaleX = zoomScale
                    scaleY = zoomScale
                    translationX = panOffset.x
                    translationY = panOffset.y + keyboardPanY
                },
            contentAlignment = Alignment.Center,
        ) {
            val availW = maxWidth.value.coerceAtLeast(1f)
            val availH = maxHeight.value.coerceAtLeast(1f)
            val fitW = if (availW / availH > curAspect) (availH * curAspect).dp else maxWidth
            val fitH = if (availW / availH > curAspect) maxHeight else (availW / curAspect).dp

            AndroidView(
                factory = { ctx ->
                    TextureView(ctx).apply {
                        isOpaque = true
                        var boundSurface: AndroidSurface? = null
                        var boundTexture: SurfaceTexture? = null
                        var boundDecoder: H264SurfaceDecoder? = null

                        fun attachTexture(st: SurfaceTexture) {
                            if (boundTexture === st && boundSurface?.isValid == true && boundDecoder != null) return
                            val oldDec = boundDecoder
                            boundDecoder = null
                            if (oldDec != null) {
                                latestOnSurfaceDestroyed(oldDec)
                            } else {
                                runCatching { boundSurface?.release() }
                            }
                            val surface = AndroidSurface(st)
                            boundTexture = st
                            boundSurface = surface
                            val dec = H264SurfaceDecoder(
                                surface = surface,
                                releaseSurfaceOnStop = true,
                                onNeedIdr = { controller.nativeClient.requestIdr() },
                                onFirstFrameRendered = { latestOnFirstFrameRendered() },
                                onVideoAspectChanged = { aspect ->
                                    activityRunMain(ctx) { latestOnDecoderAspectChanged(aspect) }
                                },
                                onRequestCodecFallback = { fromCodec, toCodec, reason ->
                                    controller.nativeClient.requestCodecFallback(fromCodec, toCodec, reason)
                                },
                                onDecodePresent = { decMs, presentMs ->
                                    controller.nativeClient.recordDecodePresent(decMs, presentMs)
                                },
                            )
                            boundDecoder = dec
                            dec.start()
                            latestOnSurfaceReady(dec)
                        }

                        surfaceTextureListener = object : TextureView.SurfaceTextureListener {
                            override fun onSurfaceTextureAvailable(st: SurfaceTexture, width: Int, height: Int) {
                                attachTexture(st)
                            }

                            override fun onSurfaceTextureSizeChanged(st: SurfaceTexture, width: Int, height: Int) {
                                if (boundSurface == null || boundSurface?.isValid != true || boundDecoder == null) {
                                    attachTexture(st)
                                }
                            }

                            override fun onSurfaceTextureDestroyed(st: SurfaceTexture): Boolean {
                                val oldDec = boundDecoder
                                boundDecoder = null
                                boundSurface = null
                                boundTexture = null
                                latestOnSurfaceDestroyed(oldDec)
                                return true
                            }

                            override fun onSurfaceTextureUpdated(st: SurfaceTexture) {}
                        }

                        val existing = surfaceTexture
                        if (isAvailable && existing != null) {
                            attachTexture(existing)
                        }
                    }
                },
                modifier = Modifier.size(width = fitW, height = fitH),
            )
        }

        // Pixel-accurate Windows 11 scale dynamic virtual cursor (exact hotspot alignment per shapeId,
        // strictly clamped to visible fitted video bounds when zoomed so it NEVER escapes into black bars!)
        if (showVirtualArrow && isConnected && hasFirstVideoFrame) {
            val bw = localSize.width.coerceAtLeast(1).toFloat()
            val bh = localSize.height.coerceAtLeast(1).toFloat()
            val visBounds = computeVisibleVideoScreenBounds(localSize, curAspect, zoomScale, panOffset, keyboardPanY)
            val baseX = fitted[0] + cursorX * fitted[2]
            val baseY = fitted[1] + cursorY * fitted[3]
            val rawScreenX = (baseX - bw * 0.5f) * zoomScale + bw * 0.5f + panOffset.x
            val rawScreenY = (baseY - bh * 0.5f) * zoomScale + bh * 0.5f + panOffset.y + keyboardPanY
            val screenX = rawScreenX.coerceIn(visBounds[0], visBounds[2])
            val screenY = rawScreenY.coerceIn(visBounds[1], visBounds[3])
            val shapeId = if (middleButtonHeld) 12 else controller.cursorShapeId
            val cursorDp = if (shapeId == 11) 21.dp else 17.dp
            val cursorSizePx = with(density) { cursorDp.toPx() }
            val (hotspotX, hotspotY) = when (shapeId) {
                0, 11 -> 1f to 1f
                2 -> (cursorSizePx * 0.30f) to (cursorSizePx * 0.06f)
                else -> (cursorSizePx * 0.5f) to (cursorSizePx * 0.5f)
            }
            val drawOffX = screenX - hotspotX
            val drawOffY = screenY - hotspotY
            // Smooth blue outline & subtle shape-hugging glow during long-press ramp & active drag-select (no outer circle)
            val dragGlowT = if (activeDragSelect) 1f else longPressProgress.coerceIn(0f, 1f)
            val dragOutlineColor = lerp(Color(0xEB000000), Color(0xFF007AFF), dragGlowT)

            val busySpin = if (shapeId == 3 || shapeId == 11) {
                val inf = rememberInfiniteTransition(label = "cursor_busy_spin")
                inf.animateFloat(
                    initialValue = 0f,
                    targetValue = 360f,
                    animationSpec = infiniteRepeatable(
                        animation = tween(durationMillis = 850, easing = LinearEasing),
                        repeatMode = RepeatMode.Restart,
                    ),
                    label = "cursor_busy_angle",
                ).value
            } else {
                0f
            }

            Canvas(
                modifier = Modifier
                    .offset { IntOffset(drawOffX.roundToInt(), drawOffY.roundToInt()) }
                    .size(cursorDp),
            ) {
                val w = size.width
                val h = size.height
                val cx = w * 0.5f
                val cy = h * 0.5f
                when (shapeId) {
                    1 -> { // Slim Windows 11 I-Beam with shape-hugging blue outline & glow in drag/hold state
                        val top = h * 0.12f
                        val bot = h * 0.88f
                        val cap = w * 0.18f
                        if (dragGlowT > 0.01f) {
                            for ((col, sw) in listOf(
                                Color(0xFF0A84FF).copy(alpha = 0.26f * dragGlowT) to 5.4f,
                                Color(0xFF0A84FF).copy(alpha = 0.54f * dragGlowT) to 3.6f,
                            )) {
                                drawLine(col, Offset(cx - cap, top), Offset(cx + cap, top), sw, StrokeCap.Round)
                                drawLine(col, Offset(cx, top), Offset(cx, bot), sw, StrokeCap.Round)
                                drawLine(col, Offset(cx - cap, bot), Offset(cx + cap, bot), sw, StrokeCap.Round)
                            }
                        }
                        for ((col, sw) in listOf(Color(0xEBFFFFFF) to 2.6f, dragOutlineColor to (1.25f + 0.30f * dragGlowT))) {
                            drawLine(col, Offset(cx - cap, top), Offset(cx + cap, top), sw, StrokeCap.Round)
                            drawLine(col, Offset(cx, top), Offset(cx, bot), sw, StrokeCap.Round)
                            drawLine(col, Offset(cx - cap, bot), Offset(cx + cap, bot), sw, StrokeCap.Round)
                        }
                    }
                    2 -> { // Refined compact pointing hand
                        val p = Path().apply {
                            moveTo(w * 0.30f, h * 0.06f)
                            lineTo(w * 0.30f, h * 0.50f)
                            lineTo(w * 0.14f, h * 0.42f)
                            lineTo(w * 0.08f, h * 0.52f)
                            lineTo(w * 0.30f, h * 0.88f)
                            lineTo(w * 0.68f, h * 0.88f)
                            lineTo(w * 0.74f, h * 0.48f)
                            lineTo(w * 0.43f, h * 0.41f)
                            lineTo(w * 0.43f, h * 0.06f)
                            close()
                        }
                        if (dragGlowT > 0.01f) {
                            drawPath(p, Color(0xFF0A84FF).copy(alpha = 0.24f * dragGlowT), style = Stroke(4.6f, cap = StrokeCap.Round, join = StrokeJoin.Round))
                            drawPath(p, Color(0xFF0A84FF).copy(alpha = 0.48f * dragGlowT), style = Stroke(2.8f, cap = StrokeCap.Round, join = StrokeJoin.Round))
                        }
                        drawPath(p, Color.White)
                        drawPath(p, dragOutlineColor, style = Stroke(1.3f + 0.30f * dragGlowT, join = StrokeJoin.Round))
                    }
                    3 -> { // Smoothly animated Windows 11 Busy / Wait spinner
                        val r = w * 0.34f
                        drawCircle(Color(0x48FFFFFF), radius = r, center = Offset(cx, cy), style = Stroke(2.2f))
                        drawArc(
                            color = Color(0xFF1A8CFF),
                            startAngle = busySpin - 90f,
                            sweepAngle = 250f,
                            useCenter = false,
                            topLeft = Offset(cx - r, cy - r),
                            size = androidx.compose.ui.geometry.Size(r * 2f, r * 2f),
                            style = Stroke(2.2f, cap = StrokeCap.Round),
                        )
                    }
                    4 -> { // Fine Crosshair
                        if (dragGlowT > 0.01f) {
                            drawLine(Color(0xFF0A84FF).copy(alpha = 0.34f * dragGlowT), Offset(cx, h * 0.10f), Offset(cx, h * 0.90f), 4.4f, StrokeCap.Round)
                            drawLine(Color(0xFF0A84FF).copy(alpha = 0.34f * dragGlowT), Offset(w * 0.10f, cy), Offset(w * 0.90f, cy), 4.4f, StrokeCap.Round)
                        }
                        for ((col, sw) in listOf(Color(0xEBFFFFFF) to 2.4f, dragOutlineColor to (1.1f + 0.30f * dragGlowT))) {
                            drawLine(col, Offset(cx, h * 0.10f), Offset(cx, h * 0.90f), sw)
                            drawLine(col, Offset(w * 0.10f, cy), Offset(w * 0.90f, cy), sw)
                        }
                    }
                    5, 6, 7, 8, 9 -> { // Slim Resize & Move arrows with crisp arrowheads
                        val layers = buildList {
                            if (dragGlowT > 0.01f) {
                                add(Color(0xFF0A84FF).copy(alpha = 0.34f * dragGlowT) to 4.6f)
                            }
                            add(Color(0xEBFFFFFF) to 2.8f)
                            add(dragOutlineColor to (1.25f + 0.30f * dragGlowT))
                        }
                        for ((col, sw) in layers) {
                            if (shapeId == 5 || shapeId == 9) {
                                drawLine(col, Offset(cx, h * 0.14f), Offset(cx, h * 0.86f), sw, StrokeCap.Round)
                                drawLine(col, Offset(cx - w * 0.13f, h * 0.27f), Offset(cx, h * 0.14f), sw, StrokeCap.Round)
                                drawLine(col, Offset(cx + w * 0.13f, h * 0.27f), Offset(cx, h * 0.14f), sw, StrokeCap.Round)
                                drawLine(col, Offset(cx - w * 0.13f, h * 0.73f), Offset(cx, h * 0.86f), sw, StrokeCap.Round)
                                drawLine(col, Offset(cx + w * 0.13f, h * 0.73f), Offset(cx, h * 0.86f), sw, StrokeCap.Round)
                            }
                            if (shapeId == 6 || shapeId == 9) {
                                drawLine(col, Offset(w * 0.14f, cy), Offset(w * 0.86f, cy), sw, StrokeCap.Round)
                                drawLine(col, Offset(w * 0.27f, cy - h * 0.13f), Offset(w * 0.14f, cy), sw, StrokeCap.Round)
                                drawLine(col, Offset(w * 0.27f, cy + h * 0.13f), Offset(w * 0.14f, cy), sw, StrokeCap.Round)
                                drawLine(col, Offset(w * 0.73f, cy - h * 0.13f), Offset(w * 0.86f, cy), sw, StrokeCap.Round)
                                drawLine(col, Offset(w * 0.73f, cy + h * 0.13f), Offset(w * 0.86f, cy), sw, StrokeCap.Round)
                            }
                            if (shapeId == 7) {
                                drawLine(col, Offset(w * 0.18f, h * 0.18f), Offset(w * 0.82f, h * 0.82f), sw, StrokeCap.Round)
                            }
                            if (shapeId == 8) {
                                drawLine(col, Offset(w * 0.82f, h * 0.18f), Offset(w * 0.18f, h * 0.82f), sw, StrokeCap.Round)
                            }
                        }
                    }
                    10 -> { // Compact Forbidden / No
                        val r = w * 0.34f
                        drawCircle(Color(0xF0FFFFFF), radius = r, center = Offset(cx, cy))
                        drawCircle(Color(0xFFEA3323), radius = r, center = Offset(cx, cy), style = Stroke(2.0f))
                        drawLine(Color(0xFFEA3323), Offset(cx - r * 0.65f, cy - r * 0.65f), Offset(cx + r * 0.65f, cy + r * 0.65f), 2.0f)
                    }
                    11 -> { // AppStarting: compact arrow + animated mini blue spinner
                        val aw = w * 0.62f
                        val ah = h * 0.78f
                        val p = Path().apply {
                            moveTo(1f, 1f)
                            lineTo(1f, ah * 0.78f)
                            lineTo(aw * 0.28f, ah * 0.60f)
                            lineTo(aw * 0.45f, ah * 0.90f)
                            lineTo(aw * 0.58f, ah * 0.84f)
                            lineTo(aw * 0.41f, ah * 0.55f)
                            lineTo(aw * 0.70f, ah * 0.55f)
                            close()
                        }
                        if (dragGlowT > 0.01f) {
                            drawPath(p, Color(0xFF0A84FF).copy(alpha = 0.24f * dragGlowT), style = Stroke(4.4f, cap = StrokeCap.Round, join = StrokeJoin.Round))
                            drawPath(p, Color(0xFF0A84FF).copy(alpha = 0.48f * dragGlowT), style = Stroke(2.6f, cap = StrokeCap.Round, join = StrokeJoin.Round))
                        }
                        drawPath(p, Color.White)
                        drawPath(p, dragOutlineColor, style = Stroke(1.25f + 0.30f * dragGlowT, join = StrokeJoin.Round))
                        val r = w * 0.19f
                        val sc = Offset(w * 0.74f, h * 0.28f)
                        drawCircle(Color(0x44FFFFFF), radius = r, center = sc, style = Stroke(1.8f))
                        drawArc(
                            color = Color(0xFF1A8CFF),
                            startAngle = busySpin - 90f,
                            sweepAngle = 240f,
                            useCenter = false,
                            topLeft = Offset(sc.x - r, sc.y - r),
                            size = androidx.compose.ui.geometry.Size(r * 2f, r * 2f),
                            style = Stroke(1.8f, cap = StrokeCap.Round),
                        )
                    }
                    12 -> { // Middle-Click Auto-Scroll Compass (native Windows middle-button icon)
                        val r = w * 0.44f
                        drawCircle(Color(0xDCFFFFFF), radius = r, center = Offset(cx, cy))
                        drawCircle(Color(0xB0000000), radius = r, center = Offset(cx, cy), style = Stroke(1.1f))
                        drawCircle(Color(0xDD000000), radius = w * 0.085f, center = Offset(cx, cy))
                        val d = r * 0.66f
                        val a = w * 0.10f
                        // Up, Down, Left, Right mini arrows
                        drawPath(Path().apply { moveTo(cx, cy - d - a); lineTo(cx - a, cy - d + a * 0.4f); lineTo(cx + a, cy - d + a * 0.4f); close() }, Color(0xDD000000))
                        drawPath(Path().apply { moveTo(cx, cy + d + a); lineTo(cx - a, cy + d - a * 0.4f); lineTo(cx + a, cy + d - a * 0.4f); close() }, Color(0xDD000000))
                        drawPath(Path().apply { moveTo(cx - d - a, cy); lineTo(cx - d + a * 0.4f, cy - a); lineTo(cx - d + a * 0.4f, cy + a); close() }, Color(0xDD000000))
                        drawPath(Path().apply { moveTo(cx + d + a, cy); lineTo(cx + d - a * 0.4f, cy - a); lineTo(cx + d - a * 0.4f, cy + a); close() }, Color(0xDD000000))
                    }
                    else -> { // Compact native Windows 11 crisp arrow with shape-hugging blue outline & glow in drag/hold state
                        val p = Path().apply {
                            moveTo(1f, 1f)
                            lineTo(1f, h * 0.78f)
                            lineTo(w * 0.25f, h * 0.60f)
                            lineTo(w * 0.40f, h * 0.90f)
                            lineTo(w * 0.51f, h * 0.85f)
                            lineTo(w * 0.36f, h * 0.55f)
                            lineTo(w * 0.64f, h * 0.55f)
                            close()
                        }
                        if (dragGlowT > 0.01f) {
                            drawPath(
                                p,
                                color = Color(0xFF0A84FF).copy(alpha = 0.24f * dragGlowT),
                                style = Stroke(width = 4.6f, cap = StrokeCap.Round, join = StrokeJoin.Round),
                            )
                            drawPath(
                                p,
                                color = Color(0xFF0A84FF).copy(alpha = 0.50f * dragGlowT),
                                style = Stroke(width = 2.8f, cap = StrokeCap.Round, join = StrokeJoin.Round),
                            )
                        }
                        drawPath(p, Color.White)
                        drawPath(
                            p,
                            color = dragOutlineColor,
                            style = Stroke(width = 1.25f + 0.35f * dragGlowT, join = StrokeJoin.Round),
                        )
                    }
                }
            }
        }

        // Top-left Compact Expandable Network HUD (hidden in PiP & before first frame)
        if (!controller.isPipMode && isConnected && hasFirstVideoFrame && controller.showDesktopNetworkHud) {
            Box(modifier = Modifier.align(Alignment.TopStart)) {
                RemoteNetworkHudOverlay(controller = controller)
            }
        }

        // Non-Obstructive Ultra-Compact Zoom Reset Pill tucked in top-end safe corner (auto-dims after 2s idle)
        if (!controller.isPipMode && isConnected && hasFirstVideoFrame && zoomScale > 1.01f) {
            var zoomPillDimmed by remember { mutableStateOf(false) }
            LaunchedEffect(zoomScale, panOffset) {
                zoomPillDimmed = false
                delay(2000L)
                zoomPillDimmed = true
            }
            val zoomPillAlpha by animateFloatAsState(
                targetValue = if (zoomPillDimmed) 0.38f else 0.92f,
                animationSpec = tween(260),
                label = "zoom_reset_pill_alpha",
            )
            val topPad = if (controller.viewOnly || controller.annotateMode) 46.dp else 8.dp
            Surface(
                onClick = {
                    panVelX = 0f
                    panVelY = 0f
                    edgeCoastActive = false
                    onZoomPanChanged(1f, Offset.Zero)
                },
                shape = CircleShape,
                color = Color(0x7A14161A),
                border = BorderStroke(0.7.dp, Color(0x28FFFFFF)),
                modifier = Modifier
                    .align(Alignment.TopEnd)
                    .padding(top = topPad, end = 10.dp)
                    .height(28.dp)
                    .graphicsLayer { alpha = zoomPillAlpha },
            ) {
                Box(
                    contentAlignment = Alignment.Center,
                    modifier = Modifier.padding(horizontal = 10.dp),
                ) {
                    Text(
                        text = String.format("%.1fx ↺", zoomScale),
                        color = Color.White,
                        fontSize = 11.sp,
                        fontWeight = FontWeight.SemiBold,
                        maxLines = 1,
                    )
                }
            }
        }

        // Req 2 & Issue 6: Pure-Black Connecting Screen with concise Chinese status & instant reconnect button
        // Never flash connecting overlay during exit dissolve!
        // Pure-black Remote Host Update overlay (keeps connection/session alive & auto-reconnects)
        if (!controller.isExiting && controller.hostUpdateActive) {
            BlackHostUpdateOverlay(
                statusText = controller.hostUpdateStatusText,
                progress = controller.hostUpdateProgress,
                stageIndex = controller.hostUpdateStageIndex,
                failed = controller.hostUpdateFailed,
                onDismiss = { controller.dismissRemoteHostUpdate() },
                onExit = {
                    controller.dismissRemoteHostUpdate()
                    onExit()
                },
            )
        } else if (!controller.isExiting && (!isConnected || !hasFirstVideoFrame)) {
            val isDisconnectedOrFailed = !isConnected && (statusText.contains("断开") || statusText.contains("失败") || statusText.contains("超时") || statusText.contains("不在线"))
            BlackConnectingOverlay(
                statusText = when {
                    controller.authChallengeRequired -> "等待输入协助验证码"
                    isConnected -> "同步桌面画面..."
                    else -> statusText.ifBlank { "连接信令服务..." }
                },
                showReconnect = isDisconnectedOrFailed,
                onReconnect = onReconnect,
                onExit = onExit,
            )
        }
    }
}

private fun activityRunMain(ctx: Context, block: () -> Unit) {
    android.os.Handler(android.os.Looper.getMainLooper()).post(block)
}
