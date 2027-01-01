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
import android.view.MotionEvent
import android.view.PointerIcon
import android.view.Surface as AndroidSurface
import android.view.TextureView
import android.view.inputmethod.InputMethodManager
import androidx.activity.ComponentActivity
import androidx.activity.compose.BackHandler
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.RepeatMode
import androidx.compose.animation.core.Spring
import androidx.compose.animation.core.animateDpAsState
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
import androidx.compose.ui.input.pointer.changedToDown
import androidx.compose.ui.input.pointer.changedToUp
import androidx.compose.foundation.gestures.calculateZoom
import androidx.compose.foundation.gestures.detectDragGestures
import androidx.compose.foundation.gestures.detectHorizontalDragGestures
import androidx.compose.foundation.gestures.detectVerticalDragGestures
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.systemGestureExclusion
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.geometry.Rect
import androidx.compose.ui.text.style.TextAlign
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
import androidx.compose.ui.input.pointer.PointerEventPass
import androidx.compose.ui.input.pointer.PointerEventType
import androidx.compose.ui.input.pointer.PointerType
import androidx.compose.ui.input.pointer.isBackPressed
import androidx.compose.ui.input.pointer.isForwardPressed
import androidx.compose.ui.input.pointer.isPrimaryPressed
import androidx.compose.ui.input.pointer.isSecondaryPressed
import androidx.compose.ui.input.pointer.isTertiaryPressed
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.layout.onGloballyPositioned
import androidx.compose.ui.layout.positionInRoot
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
import io.qlink.viewer.AndroidPermissionController
import io.qlink.viewer.CODEC_H264
import io.qlink.viewer.CODEC_HEVC
import io.qlink.viewer.H264SurfaceDecoder
import io.qlink.viewer.PermissionState
import io.qlink.viewer.QlinkIconClose
import io.qlink.viewer.QlinkIconEdit
import io.qlink.viewer.QlinkKeepAliveService
import io.qlink.viewer.QlinkRemoteKeyboardIcon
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

private fun anchoredPan(center: Offset, pan: Offset, delta: Offset, ratio: Float): Offset =
    center + (pan - center + delta) * ratio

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
    permissionController: AndroidPermissionController? = null,
    isDormantSuspended: Boolean = false,
    isAutoResuming: Boolean = false,
    onResumeFromDormant: () -> Unit = {},
    onSurfaceReady: (H264SurfaceDecoder) -> Unit,
    onSurfaceDestroyed: (H264SurfaceDecoder?) -> Unit,
    onFirstFrameReady: (H264SurfaceDecoder) -> Unit = {},
    onToggleAudioOutput: (enabled: Boolean) -> Unit,
    onToggleRelayReconnect: (forceRelay: Boolean) -> Unit,
    onForceRelayReconnect: () -> Unit = { onToggleRelayReconnect(true) },
    onExit: () -> Unit,
) {
    val context = LocalContext.current
    val permController = permissionController ?: remember(context) { AndroidPermissionController(context) }
    val keymapStore = remember(context) { KeymapProfileStore(context) }

    var cursorX by remember { mutableFloatStateOf(0.5f) }
    var cursorY by remember { mutableFloatStateOf(0.5f) }
    var zoomScale by remember { mutableFloatStateOf(1f) }
    var panOffset by remember { mutableStateOf(Offset.Zero) }
    var decoderAspect by remember(controller.decoderTransport) { mutableFloatStateOf(16f / 9f) }
    var hasDecoderAspect by remember(controller.decoderTransport) { mutableStateOf(false) }
    var orientationChosen by androidx.compose.runtime.saveable.rememberSaveable(targetId) {
        mutableStateOf(isDormantSuspended || isAutoResuming)
    }

    // Preserve local zoom when only the encoder resolution changes.
    var prevStreamDims by remember { mutableStateOf(0 to 0) }
    LaunchedEffect(controller.telemetry.activeWidth, controller.telemetry.activeHeight) {
        val w = controller.telemetry.activeWidth
        val h = controller.telemetry.activeHeight
        if (w >= 320 && h >= 240) {
            val prev = prevStreamDims
            if (prev.first >= 320 && prev.second >= 240 &&
                !sameViewportAspect(w, h, prev.first, prev.second)) {
                zoomScale = 1f
                panOffset = Offset.Zero
            }
            prevStreamDims = w to h
        }
    }
    var prevSuperResPending by remember { mutableStateOf<String?>(null) }
    LaunchedEffect(controller.superResPendingAction) {
        val cur = controller.superResPendingAction
        if (prevSuperResPending != null && cur == null) {
            zoomScale = 1f
            panOffset = Offset.Zero
        }
        prevSuperResPending = cur
    }
    var uiActivityTick by remember { mutableIntStateOf(0) }
    var showExitConfirm by remember { mutableStateOf(false) }
    var assistCodeDraft by remember(targetId, controller.assistTicket) { mutableStateOf("") }
    var middleButtonHeld by remember { mutableStateOf(false) }
    var connectHapticPlayed by remember { mutableStateOf(false) }
    var wasBackgrounded by remember { mutableStateOf(false) }
    var drawerExpanded by remember { mutableStateOf(false) }
    var drawerCanExpand by remember { mutableStateOf(true) }
    var drawerDragging by remember { mutableStateOf(false) }
    var drawerDragDeltaPx by remember { mutableFloatStateOf(0f) }
    var landscapeDrawerDragX by remember { mutableFloatStateOf(0f) }
    var keyboardActiveTab by remember { mutableIntStateOf(0) }
    var portraitStageHeightPx by remember { mutableIntStateOf(1600) }
    var stageOrigin by remember { mutableStateOf(Offset.Zero) }
    var stageWidthPx by remember { mutableIntStateOf(1080) }
    var keyboardPanelHeightPx by remember { mutableIntStateOf(0) }
    var portraitBarHeightPx by remember { mutableIntStateOf(0) }
    var landscapeRailWidthPx by remember { mutableIntStateOf(0) }
    val shellScope = rememberCoroutineScope()
    var resumeWatchdogJob by remember { mutableStateOf<Job?>(null) }
    val micPermissionGranted = permController.snapshot.isMicrophoneGranted
    var showMicPermissionSettingsDialog by remember { mutableStateOf(false) }
    var notifPromptedThisSession by remember { mutableStateOf(false) }

    var micPermissionRequestStamp by remember { mutableStateOf<io.qlink.viewer.DecoderTransport?>(null) }
    val micPermLauncher = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
        val requested = micPermissionRequestStamp
        micPermissionRequestStamp = null
        val nextState = permController.onPermissionResult(
            activity = activity,
            permission = Manifest.permission.RECORD_AUDIO,
            granted = granted,
            controller = controller,
        )
        // The global Android grant is still recorded, but a stale result
        // may not alter the new connection's microphone controls.
        if (requested == null || requested != controller.decoderTransport) return@rememberLauncherForActivityResult
        if (!granted) {
            controller.micActive = false
            if (nextState == PermissionState.PERMANENTLY_DENIED) {
                showMicPermissionSettingsDialog = true
            } else {
                controller.inlineToast = "未授予麦克风权限，无法开启语音传声"
            }
        }
    }

    val notifPermLauncher = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
        permController.onPermissionResult(
            activity = activity,
            permission = Manifest.permission.POST_NOTIFICATIONS,
            granted = granted,
            controller = controller,
        )
    }

    fun maybeRequestNotificationPermission() {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) return
        if (notifPromptedThisSession) return
        if (permController.getNotificationState(activity) == PermissionState.NOT_REQUESTED) {
            notifPromptedThisSession = true
            permController.preparePermissionRequest(Manifest.permission.POST_NOTIFICATIONS, controller)
            notifPermLauncher.launch(Manifest.permission.POST_NOTIFICATIONS)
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
            controller.mouseButtonsEditMode -> controller.mouseButtonsEditMode = false
            controller.showKeymapEditor -> controller.showKeymapEditor = false
            controller.showKeyboard -> controller.showKeyboard = false
            controller.showDrawer -> controller.showDrawer = false
            controller.precisionPointerMode -> controller.precisionPointerMode = false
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
                        (src and InputDevice.SOURCE_MOUSE_RELATIVE) == InputDevice.SOURCE_MOUSE_RELATIVE ||
                        (src and InputDevice.SOURCE_TOUCHPAD) == InputDevice.SOURCE_TOUCHPAD) && mouseName == null
                ) {
                    mouseName = dev.name
                }
            }
            controller.connectedGamepadCount = pads
            controller.connectedKeyboardName = kbName ?: "无"
            controller.connectedMouseName = mouseName ?: "无"
            if (mouseName == null) {
                controller.externalMousePointerActive = false
                controller.externalMousePointerCaptured = false
            }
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

    // On-demand Foreground Service keep-alive for connected remote session & active microphone streaming
    val micStamp = controller.decoderTransport
    val micWanted = isConnected && micStamp != null && controller.micActive && !controller.viewOnly &&
        !controller.authChallengeRequired && !controller.isExiting && !isDormantSuspended
    LaunchedEffect(isConnected, micWanted, micPermissionGranted, targetName) {
        val activeMic = micWanted && micPermissionGranted
        if (isConnected) {
            QlinkKeepAliveService.syncSessionState(
                context = context,
                sessionActive = true,
                micActive = activeMic,
                targetName = targetName,
            )
        } else {
            QlinkKeepAliveService.syncSessionState(
                context = context,
                sessionActive = false,
                micActive = false,
            )
        }
    }

    // Request POST_NOTIFICATIONS only after first frame stabilizes so the OS permission dialog never
    // steals Activity focus during initial session handshake or races with KeepAlive service start.
    LaunchedEffect(isConnected, hasFirstVideoFrame, controller.authChallengeRequired, controller.micActive, micPermissionGranted) {
        val waitingMicGrant = controller.micActive && !controller.viewOnly && !micPermissionGranted
        if (isConnected && hasFirstVideoFrame && !controller.authChallengeRequired && !waitingMicGrant) {
            delay(650L)
            maybeRequestNotificationPermission()
        }
    }

    // Real 48kHz Stereo (with Mono-HAL auto-upmix fallback) Microphone Streaming -> `sendMicPcm`
    LaunchedEffect(micStamp, micWanted, micPermissionGranted) {
        val original = micStamp ?: return@LaunchedEffect
        if (!micWanted) return@LaunchedEffect
        if (!micPermissionGranted) {
            if (micPermissionRequestStamp == null) {
                micPermissionRequestStamp = original
                permController.preparePermissionRequest(Manifest.permission.RECORD_AUDIO, controller)
                runCatching { micPermLauncher.launch(Manifest.permission.RECORD_AUDIO) }.onFailure {
                    micPermissionRequestStamp = null
                    controller.micActive = false
                    controller.inlineToast = "无法请求麦克风权限"
                }
            }
            return@LaunchedEffect
        }
        if (micPermissionRequestStamp != null && micPermissionRequestStamp != original) return@LaunchedEffect
        if (androidx.core.content.ContextCompat.checkSelfPermission(context, Manifest.permission.RECORD_AUDIO) !=
            android.content.pm.PackageManager.PERMISSION_GRANTED) {
            controller.micActive = false
            return@LaunchedEffect
        }
        val gate = controller.micCaptureGate
        val lease = gate.begin(original)
        if (lease == null) {
            if (controller.decoderTransport == original) {
                controller.micActive = false
                controller.inlineToast = "语音通道未就绪，请重新开启"
            }
            return@LaunchedEffect
        }
        try {
            maybeRequestNotificationPermission()
            withContext(Dispatchers.IO) {
                val permission = io.qlink.viewer.MicPermissionPolling(
                    nowMs = android.os.SystemClock::elapsedRealtime,
                    check = {
                        androidx.core.content.ContextCompat.checkSelfPermission(context, Manifest.permission.RECORD_AUDIO) ==
                            android.content.pm.PackageManager.PERMISSION_GRANTED
                    },
                )
                fun ownerCurrent(): Boolean = isActive && gate.current(lease)
                // A retired owner never waits for the OS check or gets reused.
                fun allowedNow(): Boolean = ownerCurrent() && permission.beforeRead()
                suspend fun failCurrent(message: String) {
                    withContext(Dispatchers.Main) {
                        if (gate.current(lease) && controller.decoderTransport == original) {
                            controller.micActive = false
                            controller.inlineToast = message
                        }
                    }
                }
                if (!allowedNow()) {
                    if (gate.current(lease) && isActive) failCurrent("麦克风权限已变更，已关闭")
                    return@withContext
                }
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
                    }.getOrNull()?.let { candidate ->
                        if (candidate.state == AudioRecord.STATE_INITIALIZED) candidate
                        else { runCatching { candidate.release() }; null }
                    }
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
                        }.getOrNull()?.let { candidate ->
                        if (candidate.state == AudioRecord.STATE_INITIALIZED) candidate
                        else { runCatching { candidate.release() }; null }
                    }
                    }
                }

                val rec = record
                if (rec == null) {
                    failCurrent("麦克风初始化失败，请检查录音权限或占用情况")
                    return@withContext
                }
                var startedOk = false
                try {
                    if (!allowedNow()) return@withContext
                    rec.startRecording()
                    startedOk = rec.recordingState == AudioRecord.RECORDSTATE_RECORDING
                    if (!startedOk) {
                        failCurrent("麦克风启动失败，可能已被其他应用占用")
                        return@withContext
                    }
                    when (io.qlink.viewer.pumpMicPcm(
                        inputChannels = if (isStereo) 2 else 1,
                        allowed = ::allowedNow,
                        read = { dst, offset, size -> rec.read(dst, offset, size, AudioRecord.READ_NON_BLOCKING) },
                        waitForData = { delay(4L) },
                            submit = { pcm ->
                                // Fresh permission on every complete 20ms packet;
                                // no Binder permission lookup under the local revoke lock.
                                if (!ownerCurrent() || !permission.beforeSubmit()) 1
                                else gate.send(lease, ::ownerCurrent, pcm, controller.nativeClient::sendMicPcm)
                            },
                    )) {
                        io.qlink.viewer.MicPumpExit.REVOKED -> Unit
                        io.qlink.viewer.MicPumpExit.READ_FAILED -> failCurrent("麦克风采集异常，已自动关闭")
                        io.qlink.viewer.MicPumpExit.TRANSPORT_CHANGED -> {
                            if (ownerCurrent() && !permission.beforeSubmit()) failCurrent("麦克风权限已变更，已关闭")
                            else failCurrent("语音通道已失效，请重新开启")
                        }
                        io.qlink.viewer.MicPumpExit.SEND_FAILED -> failCurrent("语音发送失败，已自动关闭")
                    }
                } catch (e: kotlinx.coroutines.CancellationException) {
                    throw e
                } catch (_: Exception) {
                    failCurrent("麦克风采集失败，已自动关闭")
                } finally {
                    if (startedOk) runCatching { rec.stop() }
                    runCatching { rec.release() }
                }
                // A revoked system permission may cause a quiet zero-byte read.
                // Only the same recorder may publish the failure and switch off.
                if (gate.current(lease) && !allowedNow() && isActive) {
                    failCurrent("麦克风权限已变更，已关闭")
                }
            }
        } finally {
            gate.end(lease)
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
            landscapeDrawerDragX = 0f
        }
    }

    // Unified remote input release guard: prevents stuck mouse buttons / modifiers
    // whenever opening Drawer/Keyboard/Editor/Modals or switching to View-Only mode.
    val interruptiveOverlayActive = controller.showDrawer ||
        controller.showKeyboard ||
        controller.authChallengeRequired ||
        controller.isPipMode ||
        controller.annotateMode ||
        controller.showKeymapEditor ||
        controller.mouseButtonsEditMode ||
        controller.viewOnly ||
        controller.showFileTransferModal ||
        controller.showTerminalModal ||
        controller.showPortForwardModal ||
        controller.showGuideOverlay
    LaunchedEffect(interruptiveOverlayActive) {
        if (interruptiveOverlayActive) {
            middleButtonHeld = false
            controller.releaseAllRemoteInput()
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
            controller.inlineToast = if (pending == "off") "还原结果未确认" else "超分启动超时，请检查被控端虚拟屏驱动状态"
        }
    }

    // Remote Host Update: hide 100% of chrome/modals and release remote input immediately
    LaunchedEffect(controller.hostUpdateActive) {
        if (controller.hostUpdateActive) {
            middleButtonHeld = false
            controller.releaseAllRemoteInput()
            controller.showDrawer = false
            controller.showKeyboard = false
            controller.showKeymapEditor = false
            controller.mouseButtonsEditMode = false
            controller.showGuideOverlay = false
            controller.showFileTransferModal = false
            controller.showTerminalModal = false
            controller.showPortForwardModal = false
            controller.annotateMode = false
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
    LaunchedEffect(isConnected, hasFirstVideoFrame, controller.hostUpdateActive, controller.hostUpdateAwaitingReconnect, controller.hostUpdateVersionConfirmed) {
        if (!controller.hostUpdateActive || !controller.hostUpdateAwaitingReconnect) return@LaunchedEffect
        if (!isConnected) {
            controller.hostUpdateSawDisconnect = true
            controller.hostUpdateStageIndex = 4
            controller.hostUpdateStatusText = "被控端安装重启中，正在自动重连..."
        } else if (hasFirstVideoFrame && controller.hostUpdateSawDisconnect) {
            if (controller.hostUpdateVersionConfirmed) {
                controller.dismissRemoteHostUpdate()
                controller.inlineToast = "被控端更新完成，已自动恢复连接"
            } else controller.hostUpdateStatusText = "连接已恢复，正在核验版本..."
        }
    }

    // Remote Host Update: auto-reconnect loop while Host installs update and restarts
    val latestIsConnected by rememberUpdatedState(isConnected)
    val latestOnReconnect by rememberUpdatedState(onToggleRelayReconnect)
    val latestOnForceRelayReconnect by rememberUpdatedState(onForceRelayReconnect)
    LaunchedEffect(controller.hostUpdateActive, controller.hostUpdateAwaitingReconnect) {
        if (!controller.hostUpdateActive || !controller.hostUpdateAwaitingReconnect) return@LaunchedEffect
        val startedMs = android.os.SystemClock.elapsedRealtime()
        var retryWaitMs = 3_500L
        var lastAttemptMs = startedMs
        while (controller.hostUpdateActive && controller.hostUpdateAwaitingReconnect) {
            delay(3500)
            if (!controller.hostUpdateActive || !controller.hostUpdateAwaitingReconnect) break
            if (android.os.SystemClock.elapsedRealtime() - startedMs > 120_000L) {
                controller.hostUpdateFailed = true
                controller.hostUpdateAwaitingReconnect = false
                controller.hostUpdateStatusText = if (latestIsConnected) "连接已恢复，更新版本未确认" else "等待被控端重启超时，请检查被控电脑状态"
                break
            }
            val now = android.os.SystemClock.elapsedRealtime()
            if (io.qlink.viewer.UpdateEvidence.canRetry(latestIsConnected, controller.connectionFailed, now - lastAttemptMs, retryWaitMs)) {
                // The FFI owns recovery inside a live request. Retry only a genuinely terminal request.
                lastAttemptMs = now
                retryWaitMs = (retryWaitMs * 2).coerceAtMost(30_000L)
                controller.connectionFailed = false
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

    fun triggerManualLockScreenUnlock() {
        if (!isConnected || controller.viewOnly || controller.authChallengeRequired) return
        if (!controller.hostRunningAsSystem) {
            controller.inlineToast = "被控端未以系统服务运行，请在电脑端启动 QlinkHostService 后重试"
            return
        }
        if (controller.autoUnlockPassword.isEmpty()) {
            controller.showDrawer = true
            controller.inlineToast = "请先在安全设置中保存 Windows 锁屏密码"
            return
        }
        runWithSystemUnlockAuth(
            title = "验证手机身份以解锁电脑",
            subtitle = "验证通过后将发送锁屏解锁指令",
            cancelMessage = "已取消身份验证",
            onVerified = {
                if (controller.triggerAutoUnlockNow()) {
                    controller.inlineToast = "验证通过，正在解锁电脑..."
                }
            },
        )
    }

    // Track whether we already prompted system unlock for the current Windows lock-screen episode
    var unlockPromptedThisLockCycle by remember { mutableStateOf(false) }
    // Foreground activity resumed state for pausing first-frame watchdog while backgrounded (Stage 1)
    var isActivityResumed by remember(activity) {
        mutableStateOf(activity.lifecycle.currentState.isAtLeast(Lifecycle.State.RESUMED))
    }
    // First-frame 3s/6s self-healing watchdog state (auto-fallback flag persists across its own reconnect)
    var firstFrameAutoFallbackTried by remember(targetId) { mutableStateOf(false) }
    var firstFrameAutoFallbackUsedRelay by remember(targetId) { mutableStateOf(false) }
    var firstFrameStallReason by remember(targetId) { mutableStateOf<String?>(null) }

    // Push initial quality/security policies once connected (never blindly type password on connect!)
    LaunchedEffect(isConnected) {
        if (isConnected) {
            controller.pushQualityToHost()
            if (controller.hostMuted) controller.applyHostMute(true)
            if (controller.privacyMode != PrivacyMode.OFF) controller.applyPrivacyMode(controller.privacyMode)
            if (controller.lockOnDisconnect) controller.applyLockOnDisconnect(true)
        } else {
            controller.showKeyboard = false
            controller.resetHostSessionMetadata()
            unlockPromptedThisLockCycle = false
            firstFrameStallReason = null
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

    // Active first-frame self-healing watchdog (paused while waiting for assist-code / dormant / host update):
    // 0-3.0s: periodic IDR requests
    // >=3.0s: request H.264 codec fallback once + IDR
    // >=6.0s: silent one-shot relay reconnect if zero rx on direct path & policy allows; else show stall reason + retry
    LaunchedEffect(
        isConnected,
        hasFirstVideoFrame,
        controller.authChallengeRequired,
        isDormantSuspended,
        controller.hostUpdateActive,
        controller.decoderTransport,
    ) {
        if (isDormantSuspended) {
            firstFrameAutoFallbackTried = false
            firstFrameAutoFallbackUsedRelay = false
            firstFrameStallReason = null
        }
        if (!isConnected || hasFirstVideoFrame || controller.authChallengeRequired || isDormantSuspended || controller.hostUpdateActive) {
            return@LaunchedEffect
        }
        val watchdogStamp = controller.decoderTransport ?: return@LaunchedEffect
        var startedAtMs = android.os.SystemClock.elapsedRealtime()
        var codecFallbackSent = false
        var stallHandled = false
        delay(350L)
        while (
            isConnected &&
            !hasFirstVideoFrame &&
            !controller.authChallengeRequired &&
            !isDormantSuspended &&
            !controller.hostUpdateActive
        ) {
            // Pause & reset watchdog while backgrounded (non-PiP) so Stage 1 setVideoPaused(true)
            // never triggers 3s H.264 downgrade or 6s relay reconnect.
            if (!isActivityResumed && !controller.isPipMode) {
                startedAtMs = android.os.SystemClock.elapsedRealtime()
                codecFallbackSent = false
                stallHandled = false
                delay(400L)
                continue
            }
            val blocked = controller.captureBlockedReason.trim()
            val localizedBlocked = localizeCaptureBlockedReason(blocked)
            if (localizedBlocked != null) {
                if (firstFrameStallReason != localizedBlocked) {
                    firstFrameStallReason = localizedBlocked
                }
                startedAtMs = android.os.SystemClock.elapsedRealtime()
                codecFallbackSent = false
                stallHandled = false
                // No keyframe can be generated until capture is unblocked.
                delay(650L)
                continue
            } else if (!stallHandled && firstFrameStallReason != null) {
                firstFrameStallReason = null
            }
            val elapsedMs = android.os.SystemClock.elapsedRealtime() - startedAtMs
            val hasReceivedVideo = controller.lastVideoFrameAtMs > 0L
            if (!codecFallbackSent && hasReceivedVideo && controller.decoderCallbacks.ready(watchdogStamp) &&
                controller.lastReceivedVideoCodec == CODEC_HEVC && elapsedMs >= 3_000L) {
                codecFallbackSent = true
                controller.nativeClient.decoderFallback(watchdogStamp, CODEC_HEVC, CODEC_H264, "first_frame_timeout")
            }
            // The FFI handles missing transport frames and the decoder owns missing
            // keyframe/output recovery. Don't add a parallel 650ms IDR loop here.
            if (elapsedMs >= 6_000L) {
                if (!stallHandled) {
                    stallHandled = true
                    val isOnRelayPath = controller.telemetry.isRelayOnly
                    // Pure video arrival check so audio packets never mask a video MTU blackhole
                    val noVideoRx = controller.lastVideoFrameAtMs == 0L
                    when (
                        val decision = resolveFirstFrameStallDecision(
                            autoFallbackAlreadyTried = firstFrameAutoFallbackTried,
                            isOnRelayPath = isOnRelayPath,
                            noVideoRx = noVideoRx,
                            allowRelay = (controller.allowPureRelay || controller.allowCfRelay) &&
                                controller.telemetry.routeCode?.let { it in 0..2 } == true,
                            captureBlockedReason = blocked,
                        )
                    ) {
                        FirstFrameStallDecision.SilentRelayFallback -> {
                            firstFrameAutoFallbackTried = true
                            // Keep the user request and its remaining startup budget.
                            // The explicit manual retry button still creates a new one.
                            if (controller.nativeClient.retryStartupRelay(watchdogStamp)) {
                                firstFrameAutoFallbackUsedRelay = true
                                firstFrameStallReason = null
                                return@LaunchedEffect
                            }
                            firstFrameStallReason = "尚未收到远程画面，请检查网络后重试"
                        }
                        is FirstFrameStallDecision.ShowStallReason -> {
                            firstFrameStallReason = decision.reason
                        }
                    }
                }
            }
            delay(650L)
        }
    }

    // Bidirectional local clipboard -> Host sync
    LaunchedEffect(isConnected, controller.clipboardSyncEnabled, controller.viewOnly) {
        if (!isConnected || !controller.clipboardSyncEnabled || controller.viewOnly) return@LaunchedEffect
        val cm = context.getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager ?: return@LaunchedEffect
        val listener = ClipboardManager.OnPrimaryClipChangedListener {
            val txt = cm.readClipboardText(context) ?: return@OnPrimaryClipChangedListener
            if (txt.isNotEmpty() && !exceedsClipboardUtf8Cap(txt) && txt != controller.lastSyncedClipboard) {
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
        orientationChosen = true
        val nextLand = !controller.isLandscape
        runCatching {
            activity.requestedOrientation = if (nextLand) {
                ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE
            } else {
                ActivityInfo.SCREEN_ORIENTATION_PORTRAIT
            }
        }
        bumpUiActivity()
    }

    val cameraActive = controller.keymapEnabled && keymapStore.activeProfile.camera3D.enabled &&
        !interruptiveOverlayActive && !controller.isPipMode && hasFirstVideoFrame
    // Automatically sync host native cursor visibility (hidden whenever virtual cursor is rendered)
    LaunchedEffect(
        isConnected,
        controller.viewOnly,
        controller.inputMode,
        controller.virtualMouseInTouch,
        controller.precisionPointerMode,
        controller.externalMouseMode,
        controller.externalMousePointerActive,
        controller.externalMousePointerCaptured,
        cameraActive,
    ) {
        controller.cameraCapturing = cameraActive
        if (isConnected) {
            controller.syncHostCursorVisibility()
        } else {
            connectHapticPlayed = false
        }
    }

    // Perceptible gentle double-pulse haptic once when connection succeeds & first desktop frame displays
    LaunchedEffect(hasFirstVideoFrame) {
        if (hasFirstVideoFrame) {
            firstFrameAutoFallbackTried = false
            firstFrameAutoFallbackUsedRelay = false
            firstFrameStallReason = null
            if (!connectHapticPlayed) {
                connectHapticPlayed = true
                RemoteHaptics.connectSuccess(context, controller.keyClickHaptic)
            }
        }
    }

    // Three-Stage Balanced Mobile Lifecycle Guard:
    // - Stage 1 (ON_STOP): immediately pause video (0 bandwidth/GPU), notify QlinkKeepAliveService
    //   to start user-configured grace countdown (default 3m) with smart deferral for PiP & active file transfers.
    // - Stage 2 (grace expired): QlinkKeepAliveService stops foreground & emits GRACE_EXPIRED_SUSPEND,
    //   MainActivity gracefully disconnects Host and preserves SessionSnapshot (never kicks back to home!).
    // - Stage 3 (ON_RESUME): within grace -> 0ms unpause + IDR; after dormant -> in-place auto-resume.
    val curConnected by rememberUpdatedState(isConnected)
    val curTargetName by rememberUpdatedState(targetName)
    val curDormantSuspended by rememberUpdatedState(isDormantSuspended)
    val curAutoResuming by rememberUpdatedState(isAutoResuming)
    val curResumeFromDormant by rememberUpdatedState(onResumeFromDormant)
    val curReconnect by rememberUpdatedState(onToggleRelayReconnect)
    DisposableEffect(activity) {
        val observer = LifecycleEventObserver { _, event ->
            when (event) {
                Lifecycle.Event.ON_PAUSE -> {
                    isActivityResumed = false
                    middleButtonHeld = false
                    controller.releaseAllRemoteInput()
                }
                Lifecycle.Event.ON_STOP -> {
                    isActivityResumed = false
                    middleButtonHeld = false
                    controller.releaseAllRemoteInput()
                    val inAndroidPip = Build.VERSION.SDK_INT >= Build.VERSION_CODES.N && activity.isInPictureInPictureMode
                    val mainPip = (activity as? io.qlink.viewer.MainActivity)?.isInPipModeState == true
                    val inPip = inAndroidPip || mainPip
                    val exempt = activity.isChangingConfigurations ||
                        controller.isExiting ||
                        android.os.SystemClock.elapsedRealtime() < controller.suppressBackgroundDisconnectUntilMs
                    if (!exempt && curConnected && !curDormantSuspended) {
                        wasBackgrounded = true
                        resumeWatchdogJob?.cancel()
                        if (!inPip) {
                            controller.nativeClient.setVideoPaused(true)
                        }
                        QlinkKeepAliveService.setPipActive(context, inPip)
                        QlinkKeepAliveService.enterBackgroundGrace(
                            context = context,
                            graceSec = QlinkKeepAliveService.readBgGraceSec(context),
                        )
                    }
                }
                Lifecycle.Event.ON_RESUME -> {
                    isActivityResumed = true
                    // Refresh live permission state (including mic/notifications) when returning from system Settings.
                    permController.refresh(activity)
                    QlinkKeepAliveService.returnToForeground(context)
                    val mainAct = activity as? io.qlink.viewer.MainActivity
                    val pausedByPipDismiss = mainAct?.remoteBackgroundPausedByPipDismiss == true
                    mainAct?.remoteBackgroundPausedByPipDismiss = false
                    if (curDormantSuspended) {
                        wasBackgrounded = false
                        resumeWatchdogJob?.cancel()
                        curResumeFromDormant()
                    } else {
                        // Re-sync KeepAlive FGS on foreground return.
                        if (curConnected) {
                            val activeMic = controller.micActive && !controller.viewOnly && permController.snapshot.isMicrophoneGranted
                            QlinkKeepAliveService.syncSessionState(
                                context = context,
                                sessionActive = true,
                                micActive = activeMic,
                                targetName = curTargetName,
                            )
                        }
                        // Sync external clipboard copied while app was backgrounded (short delay for Android 10+ window focus)
                        if (curConnected && controller.clipboardSyncEnabled && !controller.viewOnly) {
                            shellScope.launch {
                                delay(180L)
                                if (curConnected && controller.clipboardSyncEnabled && !controller.viewOnly) {
                                    val cm = context.getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager
                                    val txt = cm?.readClipboardText(context).orEmpty()
                                    if (txt.isNotEmpty() && !exceedsClipboardUtf8Cap(txt) && txt != controller.lastSyncedClipboard) {
                                        controller.lastSyncedClipboard = txt
                                        controller.nativeClient.sendClipboard(txt)
                                    }
                                }
                            }
                        }
                        val inPipNow = (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N && activity.isInPictureInPictureMode) ||
                            (mainAct?.isInPipModeState == true)
                        if ((wasBackgrounded || pausedByPipDismiss) && !inPipNow) {
                            wasBackgrounded = false
                            if (!curConnected) {
                                if (!curAutoResuming && controller.connectionFailed && !controller.hostUpdateActive) {
                                    controller.connectionFailed = false
                                    curReconnect(controller.forceRelayBoost)
                                }
                            } else {
                                // Stage 3A: returned within grace period -> sample beforeTs first, then 0ms unpause + single IDR + watchdog
                                val beforeTs = controller.lastVideoFrameAtMs
                                controller.nativeClient.setVideoPaused(false)
                                controller.nativeClient.requestIdr()
                                resumeWatchdogJob?.cancel()
                                resumeWatchdogJob = shellScope.launch {
                                    delay(3500L)
                                    if (!curDormantSuspended && !controller.hostUpdateActive) {
                                        if (!curConnected && controller.connectionFailed) {
                                            controller.connectionFailed = false
                                            curReconnect(controller.forceRelayBoost)
                                        } else if (curConnected && controller.lastVideoFrameAtMs <= beforeTs && controller.captureBlockedReason.isBlank()) {
                                            controller.nativeClient.requestIdr()
                                        }
                                    }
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
            resumeWatchdogJob?.cancel()
            activity.lifecycle.removeObserver(observer)
        }
    }

    // Req 13: Track Android native PiP state reactively via MainActivity.onPictureInPictureModeChanged so video fills PiP cleanly and never crashes on restore
    val mainActivityPip = (activity as? io.qlink.viewer.MainActivity)?.isInPipModeState ?: false
    val isInAndroidPip = mainActivityPip || (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N && activity.isInPictureInPictureMode)
    LaunchedEffect(isInAndroidPip) {
        val prevPip = controller.isPipMode
        controller.isPipMode = isInAndroidPip
        QlinkKeepAliveService.setPipActive(context, isInAndroidPip)
        // If PiP ended while app is still in background (e.g., user dismissed PiP window),
        // immediately pause video and start grace countdown!
        val isForeground = activity.lifecycle.currentState.isAtLeast(Lifecycle.State.STARTED)
        if (prevPip && !isInAndroidPip && !isForeground && curConnected && !curDormantSuspended && !controller.isExiting) {
            wasBackgrounded = true
            controller.nativeClient.setVideoPaused(true)
            QlinkKeepAliveService.enterBackgroundGrace(
                context = context,
                graceSec = QlinkKeepAliveService.readBgGraceSec(context),
            )
        }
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
            controller.releaseAllRemoteInput()
            QlinkKeepAliveService.syncSessionState(
                context = context,
                sessionActive = false,
                micActive = false,
            )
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
    LaunchedEffect(targetId, hasFirstVideoFrame, hasDecoderAspect, isActivityResumed, isInAndroidPip) {
        if (orientationChosen || !hasFirstVideoFrame || !isActivityResumed || isInAndroidPip ||
            !isConnected || controller.isExiting || isDormantSuspended || isAutoResuming ||
            controller.hostUpdateActive || controller.hostUpdateAwaitingReconnect
        ) return@LaunchedEffect
        if (!hasDecoderAspect && activeDisp == null) return@LaunchedEffect
        orientationChosen = true
        if (effectiveAspect > 1.05f &&
            (Build.VERSION.SDK_INT < Build.VERSION_CODES.N || !activity.isInMultiWindowMode)
        ) {
            // Trust the measured window for layout even when Android declines
            // rotation on large screens, foldables or a fixed-orientation display.
            runCatching { activity.requestedOrientation = ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE }
        }
    }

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

    // Observe IME hide transition (`true -> false`, 650ms debounce) while in IME tab to auto-reset `showKeyboard = false`
    // without tearing down SentinelImeEditText during brief IME language/voice-input transitions.
    var imeWasVisibleInImeTab by remember { mutableStateOf(false) }
    LaunchedEffect(controller.showKeyboard, keyboardActiveTab) {
        if (!controller.showKeyboard || keyboardActiveTab != 0) {
            imeWasVisibleInImeTab = false
        }
    }
    LaunchedEffect(imeVisible, controller.showKeyboard, keyboardActiveTab) {
        if (controller.showKeyboard && keyboardActiveTab == 0) {
            if (imeVisible) {
                imeWasVisibleInImeTab = true
            } else if (imeWasVisibleInImeTab) {
                delay(650L)
                if (!imeVisible && controller.showKeyboard && keyboardActiveTab == 0) {
                    controller.showKeyboard = false
                    keyboardPanelHeightPx = 0
                    imeWasVisibleInImeTab = false
                    bumpUiActivity()
                }
            }
        }
    }

    val activeKeyboardPanelPx = if (controller.showKeyboard) keyboardPanelHeightPx else 0
    val imeBarReservePx = with(shellDensity) { 46.dp.toPx() }.roundToInt()
    val occludedKeyboardPx = if (controller.showKeyboard) {
        maxOf(imeBottomPx + imeBarReservePx, activeKeyboardPanelPx)
    } else {
        imeBottomPx
    }
    // Follow only a deliberate click. Hover, inertia and pinch clamping can move
    // the displayed cursor without changing the remote insertion point.
    var keyboardAnchor by remember(controller.showKeyboard, keyboardActiveTab) { mutableFloatStateOf(cursorY) }
    var manualShift by remember(controller.showKeyboard, keyboardActiveTab, portraitStageHeightPx, stageWidthPx) {
        mutableStateOf<Float?>(null)
    }
    val stageHeight = portraitStageHeightPx.coerceAtLeast(1).toFloat()
    val imageHeight = min(stageHeight, stageWidthPx / effectiveAspect.coerceIn(0.3f, 4f)) * zoomScale
    val covered = if (occludedKeyboardPx > 16) occludedKeyboardPx.toFloat() else 0f
    val margin = with(shellDensity) { 36.dp.toPx() }
    val targetKeyboardPanY = keyboardShift(stageHeight, imageHeight, panOffset.y, keyboardAnchor, covered, margin, manualShift)
    val animatedShift by animateFloatAsState(
        targetValue = targetKeyboardPanY,
        animationSpec = spring(dampingRatio = 1f, stiffness = Spring.StiffnessMedium),
        label = "keyboard_viewport_pan_y",
    )
    val animatedKeyboardPanY = keyboardShift(
        stageHeight, imageHeight, panOffset.y, keyboardAnchor, covered, margin, manualShift ?: animatedShift,
    )
    val isWinlogonServiceBlocked = isConnected && !hasFirstVideoFrame &&
        controller.captureBlockedReason.trim() == "winlogon_requires_service"
    val hideOverlayChrome = controller.hostUpdateActive || controller.showGuideOverlay ||
        isInAndroidPip || isWinlogonServiceBlocked
    val showActionBar = !hideOverlayChrome && !controller.viewOnly && !controller.toolbarCollapsed &&
        !controller.showKeyboard && !imeVisible && occludedKeyboardPx <= 24 &&
        !controller.showKeymapEditor && !controller.mouseButtonsEditMode &&
        isConnected && hasFirstVideoFrame

    val targetStageEndPad = if (controller.isLandscape && showActionBar) {
        with(shellDensity) { landscapeRailWidthPx.toDp() }
    } else {
        0.dp
    }
    val targetStageBottomPad = if (!controller.isLandscape && showActionBar) {
        with(shellDensity) { portraitBarHeightPx.toDp() }
    } else {
        0.dp
    }
    val stageEndPad by animateDpAsState(
        targetValue = targetStageEndPad,
        animationSpec = tween(200),
        label = "stage_end_pad",
    )
    val stageBottomPad by animateDpAsState(
        targetValue = targetStageBottomPad,
        animationSpec = tween(200),
        label = "stage_bottom_pad",
    )

    Box(
        modifier = Modifier
            .fillMaxSize()
            .background(RemoteColors.CanvasBlack)
            .onSizeChanged { sz ->
                if (sz.width > 0 && sz.height > 0) {
                    val actualIsLandscape = sz.width > sz.height
                    if (controller.isLandscape != actualIsLandscape) {
                        controller.isLandscape = actualIsLandscape
                    }
                }
            },
    ) {
        // LAYER 1: SINGLE PERSISTENT Video Stage + Virtual Cursor + Annotation Overlay
        Box(
            modifier = Modifier
                .fillMaxSize()
                .padding(end = stageEndPad, bottom = stageBottomPad)
                .then(safeMod)
                .onGloballyPositioned { stageOrigin = it.positionInRoot() }
                .onSizeChanged {
                    stageWidthPx = it.width.coerceAtLeast(1)
                    portraitStageHeightPx = it.height.coerceAtLeast(1)
                },
        ) {
            RemoteVideoTouchStage(
                controller = controller,
                targetName = targetName,
                isConnected = isConnected,
                hasFirstVideoFrame = hasFirstVideoFrame,
                statusText = statusText,
                firstFrameStallReason = firstFrameStallReason,
                isDormantSuspended = isDormantSuspended,
                isAutoResuming = isAutoResuming,
                onResumeFromDormant = onResumeFromDormant,
                videoAspect = effectiveAspect,
                zoomScale = zoomScale,
                panOffset = panOffset,
                keyboardPanY = animatedKeyboardPanY,
                imeVisible = imeVisible,
                cursorX = cursorX,
                cursorY = cursorY,
                onCursorMoved = { nx, ny -> cursorX = nx; cursorY = ny },
                onKeyboardAnchor = { y ->
                    keyboardAnchor = y
                    manualShift = null
                },
                onTransforming = {
                    if (covered > 0f && manualShift == null) manualShift = animatedKeyboardPanY
                },
                onZoomPanChanged = { z, p ->
                    zoomScale = z
                    panOffset = p
                    if (z == 1f) manualShift = null
                },
                onDecoderAspectChanged = {
                    if (hasDecoderAspect && abs(decoderAspect - it) > 0.02f) {
                        zoomScale = 1f
                        panOffset = Offset.Zero
                    }
                    decoderAspect = it
                    hasDecoderAspect = true
                },
                onSurfaceReady = onSurfaceReady,
                onSurfaceDestroyed = onSurfaceDestroyed,
                onFirstFrameReady = onFirstFrameReady,
                middleButtonHeld = middleButtonHeld || controller.externalMiddleButtonHeld,
                onOpenKeyboard = {
                    controller.showDrawer = false
                    controller.showKeyboard = true
                    bumpUiActivity()
                },
                onInteraction = ::bumpUiActivity,
                onReconnect = {
                    firstFrameStallReason = null
                    if (firstFrameAutoFallbackTried &&
                        (firstFrameAutoFallbackUsedRelay || controller.telemetry.isRelayOnly) &&
                        (controller.allowPureRelay || controller.allowCfRelay)
                    ) {
                        latestOnForceRelayReconnect()
                    } else {
                        onToggleRelayReconnect(controller.forceRelayBoost)
                    }
                },
                onManualUnlock = if (isWinlogonServiceBlocked || controller.hostSessionLocked) {
                    ::triggerManualLockScreenUnlock
                } else null,
                onExit = {
                    controller.releaseAllRemoteInput()
                    onExit()
                },
            )

            // Screen Annotation Drawing Overlay (Watch-Only & Controller modes)
            var annStrokeSeq by remember { mutableStateOf(1L) }
            val annStrokes = remember { mutableStateListOf<Pair<List<Offset>, Long>>() }
            val currentStroke = remember { mutableStateListOf<Offset>() }
            var annSentCount by remember { mutableStateOf(0) }
            var annLastFlushMs by remember { mutableStateOf(0L) }
            var annSize by remember { mutableStateOf(IntSize(1, 1)) }
            fun flushAnnDelta(force: Boolean) {
                if (annSentCount >= currentStroke.size) return
                val nowMs = android.os.SystemClock.uptimeMillis()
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
            if (!hideOverlayChrome && controller.annotateMode && isConnected && hasFirstVideoFrame && !controller.showDrawer && !controller.showKeymapEditor) {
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
            if (!hideOverlayChrome && (controller.viewOnly || controller.annotateMode) && !controller.showDrawer && !controller.showKeymapEditor && isConnected && hasFirstVideoFrame) {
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
                            QlinkIconEdit(tint = Color.White, size = 14.dp)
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
        }

        // LAYER 2: Keymap Runtime Overlay (full unpadded coordinate frame — exact parity with KeymapEditorScreen)
        if (!hideOverlayChrome &&
            !controller.viewOnly &&
            controller.keymapEnabled &&
            !controller.authChallengeRequired &&
            !controller.annotateMode &&
            !controller.showDrawer &&
            !controller.showKeyboard &&
            !imeVisible &&
            occludedKeyboardPx <= 24 &&
            !controller.showKeymapEditor &&
            !controller.mouseButtonsEditMode &&
            isConnected &&
            hasFirstVideoFrame
        ) {
            KeymapRuntimeOverlay(
                controller = controller,
                profile = keymapStore.activeProfile,
                cameraZoom = zoomScale,
                onMouseButton = { button, down ->
                    if (keymapStore.activeProfile.camera3D.enabled ||
                        (controller.inputMode == ControlInputMode.TOUCH && !controller.precisionPointerMode && !controller.virtualMouseInTouch)
                    ) controller.mouseButton(button, down)
                    else controller.mouseButton(button, down, cursorX, cursorY)
                },
                onCameraTransform = { center, step, next ->
                    val width = stageWidthPx.toFloat()
                    val height = portraitStageHeightPx.toFloat()
                    val aspect = effectiveAspect.coerceIn(.3f, 4f)
                    val ratio = next / zoomScale
                    val anchor = center - stageOrigin - Offset(width / 2f, height / 2f + animatedKeyboardPanY)
                    val target = anchoredPan(anchor, panOffset, step, ratio)
                    val limitX = ((min(width, height * aspect) * next - width) / 2f).coerceAtLeast(0f)
                    val limitY = ((min(height, width / aspect) * next - height) / 2f).coerceAtLeast(0f)
                    panOffset = Offset(target.x.coerceIn(-limitX, limitX), target.y.coerceIn(-limitY, limitY))
                    zoomScale = next
                },
                onCanvasTap = tap@{ rootPoint ->
                    if (controller.viewOnly || controller.showKeyboard || controller.anyMouseHeld) return@tap
                    val point = rootPoint - stageOrigin
                    val width = stageWidthPx.toFloat()
                    val height = portraitStageHeightPx.toFloat()
                    val aspect = effectiveAspect.coerceIn(.3f, 4f)
                    val x = cameraTapAxis(point.x, width, min(width, height * aspect), zoomScale, panOffset.x) ?: return@tap
                    val y = cameraTapAxis(point.y, height, min(height, width / aspect), zoomScale, panOffset.y + animatedKeyboardPanY) ?: return@tap
                    cursorX = x
                    cursorY = y
                    controller.nativeClient.sendMouseButtonAt(x, y, 1, true)
                    controller.nativeClient.sendMouseButtonAt(x, y, 1, false)
                    controller.consumeFullscreenWindowToggle(x, y)
                },
                onOpenKeyboard = {
                    controller.showDrawer = false
                    controller.showKeyboard = true
                    bumpUiActivity()
                },
                onInteraction = ::bumpUiActivity,
            )
        }

        // LAYER 3: Floating Mouse Buttons & Scrollbar (full unpadded frame, safe insets & toolbar avoided)
        // Keep buttons missing from a keyboard-only profile. A camera zone uses
        // relative movement, so absolute floating buttons must not warp its cursor.
        val profile = keymapStore.activeProfile
        val mappedControls = remember(controller.keymapEnabled, profile) {
            if (!controller.keymapEnabled) emptySet<Int>() else profile.widgets.mapNotNull {
                when (it.type) {
                    KeymapWidgetType.MOUSE_BUTTON -> it.mouseButton
                    KeymapWidgetType.SCROLL_WHEEL -> 0
                    else -> null
                }
            }.toSet()
        }
        val allowFloatingMouseOrbs = controller.mouseButtonsEditMode ||
            (!(controller.keymapEnabled && profile.camera3D.enabled) && controller.showMouseButtons &&
                (controller.inputMode == ControlInputMode.MOUSE_POINTER || controller.precisionPointerMode))
        if (!hideOverlayChrome &&
            !controller.viewOnly &&
            isConnected &&
            hasFirstVideoFrame &&
            allowFloatingMouseOrbs && !controller.annotateMode && !controller.authChallengeRequired &&
            !controller.showDrawer &&
            !controller.showKeyboard &&
            !imeVisible &&
            occludedKeyboardPx <= 24 &&
            !controller.showKeymapEditor
        ) {
            FloatingMouseOrbsBar(
                mappedControls = mappedControls,
                controller = controller,
                isLandscape = controller.isLandscape,
                actionBarVisible = showActionBar,
                videoAspect = effectiveAspect,
                onButton = { btn, pressed ->
                    if (btn == 3) middleButtonHeld = pressed
                    controller.mouseButton(btn, pressed, cursorX, cursorY)
                    if (btn == 1 && !pressed) {
                        controller.consumeFullscreenWindowToggle(cursorX, cursorY)
                    }
                },
                onScroll = { dy ->
                    if (!controller.viewOnly) controller.nativeClient.sendMouseWheel(0, dy)
                },
                onInteraction = ::bumpUiActivity,
            )
        }

        // LAYER 4: Toolbars (Portrait bottom bar / Landscape far-right 44dp rail with cutout & navBar insets)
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
                onExit = {
                    controller.releaseAllRemoteInput()
                    onExit()
                },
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
                onExit = {
                    controller.releaseAllRemoteInput()
                    onExit()
                },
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

        // LAYER 5: FloatingControlOrb — ABOVE keymap & mouse buttons so it is NEVER covered!
        if (!hideOverlayChrome &&
            (controller.toolbarCollapsed || controller.showKeyboard || controller.viewOnly) &&
            !controller.showDrawer &&
            !controller.showKeymapEditor &&
            !controller.mouseButtonsEditMode &&
            isConnected &&
            hasFirstVideoFrame
        ) {
            FloatingControlOrb(
                isLandscape = controller.isLandscape,
                avoidKeyboardBottom = controller.showKeyboard || imeVisible,
                keyboardOverlapPx = occludedKeyboardPx,
                onExpandToolbar = {
                    if (controller.showKeyboard || imeVisible) {
                        dismissSoftKeyboard()
                        controller.showKeyboard = false
                        keyboardPanelHeightPx = 0
                        controller.toolbarCollapsed = false
                    } else if (controller.viewOnly) {
                        controller.showDrawer = true
                    } else if (controller.isLandscape) {
                        controller.toolbarCollapsed = false
                        controller.showDrawer = true
                    } else {
                        controller.toolbarCollapsed = false
                    }
                    bumpUiActivity()
                },
                onInteraction = ::bumpUiActivity,
            )
        }

        // LAYER 6: Drawer Scrim + Responsive Action Drawer (Portrait pull-down entire top header / Landscape right-swipe)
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
            val portraitTopDragModifier = Modifier.pointerInput(drawerCanExpand, drawerExpanded, portraitStageHeightPx) {
                val expandThreshPx = with(shellDensity) { 28.dp.toPx() }
                val collapseThreshPx = with(shellDensity) { 34.dp.toPx() }
                val dismissThreshPx = with(shellDensity) { 30.dp.toPx() }
                val flingVelPx = with(shellDensity) { 10.dp.toPx() }
                val maxDragPx = with(shellDensity) { 260.dp.toPx() }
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
                    Column(
                        modifier = Modifier
                            .fillMaxSize()
                            .navigationBarsPadding(),
                    ) {
                        Box(
                            modifier = Modifier
                                .fillMaxWidth()
                                .height(32.dp)
                                .then(portraitTopDragModifier)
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
                                    .width(40.dp)
                                    .height(4.dp)
                                    .clip(CircleShape)
                                    .background(Color(0x66FFFFFF))
                            )
                        }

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
                            onExitRemote = {
                                controller.releaseAllRemoteInput()
                                onExit()
                            },
                            onCloseDrawer = {
                                controller.showDrawer = false
                                bumpUiActivity()
                            },
                            topDragModifier = portraitTopDragModifier,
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
        } else {
            val animLandDragX by animateFloatAsState(
                targetValue = landscapeDrawerDragX,
                animationSpec = spring(dampingRatio = 0.85f, stiffness = Spring.StiffnessMedium),
                label = "land_drawer_drag_x",
            )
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
                modifier = Modifier
                    .align(Alignment.CenterEnd)
                    .graphicsLayer { translationX = animLandDragX.coerceAtLeast(0f) }
                    .pointerInput(Unit) {
                        val dismissPx = with(shellDensity) { 64.dp.toPx() }
                        val flingPx = with(shellDensity) { 12.dp.toPx() }
                        var lastDx = 0f
                        detectHorizontalDragGestures(
                            onDragStart = {
                                landscapeDrawerDragX = 0f
                                lastDx = 0f
                            },
                            onDragEnd = {
                                if (landscapeDrawerDragX > dismissPx || lastDx > flingPx) {
                                    controller.showDrawer = false
                                    bumpUiActivity()
                                }
                                landscapeDrawerDragX = 0f
                                lastDx = 0f
                            },
                            onDragCancel = {
                                landscapeDrawerDragX = 0f
                                lastDx = 0f
                            },
                        ) { _, dragAmount ->
                            lastDx = dragAmount
                            landscapeDrawerDragX = (landscapeDrawerDragX + dragAmount).coerceAtLeast(0f)
                        }
                    },
            ) {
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
                    onExitRemote = {
                        controller.releaseAllRemoteInput()
                        onExit()
                    },
                    onCloseDrawer = {
                        controller.showDrawer = false
                        bumpUiActivity()
                    },
                    onAuthenticateSystemUnlock = ::runWithSystemUnlockAuth,
                    modifier = Modifier
                        .fillMaxHeight()
                        .windowInsetsPadding(WindowInsets.displayCutout.union(WindowInsets.systemBars))
                        .width(340.dp),
                )
            }
        }

        // Manual Lock-Screen Biometric / PIN Unlock Pill when hostSessionLocked is active
        if (!hideOverlayChrome &&
            isConnected &&
            hasFirstVideoFrame &&
            controller.hostSessionLocked &&
            !controller.authChallengeRequired &&
            !controller.viewOnly &&
            !controller.showDrawer &&
            !controller.showKeyboard &&
            !imeVisible &&
            !controller.showKeymapEditor &&
            !isDormantSuspended
        ) {
            Surface(
                onClick = ::triggerManualLockScreenUnlock,
                shape = CircleShape,
                color = Color(0xCC12141A),
                border = BorderStroke(0.8.dp, Color(0x47FFFFFF)),
                shadowElevation = 10.dp,
                modifier = Modifier
                    .align(Alignment.BottomCenter)
                    .navigationBarsPadding()
                    .padding(bottom = if (showActionBar && !controller.isLandscape) 68.dp else 20.dp),
            ) {
                Row(
                    modifier = Modifier.padding(horizontal = 16.dp, vertical = 9.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(7.dp),
                ) {
                    Text(
                        text = "验证解锁电脑",
                        color = Color.White,
                        fontSize = 13.sp,
                        fontWeight = FontWeight.SemiBold,
                    )
                }
            }
        }

        // LAYER 7: TriModalKeyboardPanel (OUTSIDE safeMod -> zero duplicate navigationBars padding!)
        androidx.compose.animation.AnimatedVisibility(
            visible = !hideOverlayChrome && !controller.viewOnly && controller.showKeyboard,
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
                onActiveTabChanged = { keyboardActiveTab = it },
                onInteraction = ::bumpUiActivity,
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
                                controller.releaseAllRemoteInput()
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
                            QlinkIconClose(tint = Color(0xAAFFFFFF), size = 11.dp)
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

        // Pure-black Remote Host Update overlay rendered topmost above all floating controls/HUD/bars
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
        }

        controller.inlineToast?.let { msg ->
            val toastModifier = if (controller.showDrawer) {
                if (controller.isLandscape) {
                    Modifier
                        .align(Alignment.TopCenter)
                        .windowInsetsPadding(WindowInsets.statusBars.union(WindowInsets.displayCutout))
                        .padding(top = 12.dp, start = 20.dp, end = 356.dp)
                } else {
                    Modifier
                        .align(Alignment.TopCenter)
                        .statusBarsPadding()
                        .padding(top = 12.dp, start = 20.dp, end = 20.dp)
                }
            } else {
                Modifier
                    .align(Alignment.BottomCenter)
                    .navigationBarsPadding()
                    .padding(bottom = if (showActionBar && !controller.isLandscape) 64.dp else 24.dp, start = 20.dp, end = 20.dp)
            }
            Surface(
                shape = CircleShape,
                color = Color(0xDC16181D),
                border = BorderStroke(0.6.dp, RemoteColors.Divider),
                modifier = toastModifier,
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
                keymapScale = controller.keymapScale,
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

    if (showMicPermissionSettingsDialog) {
        AppleModalSheetDialog(
            onDismiss = { showMicPermissionSettingsDialog = false },
            title = "需要麦克风权限",
            subtitle = "麦克风权限已被拒绝，请前往系统设置手动开启后再使用远程语音传声。",
            darkTheme = true,
            primaryLabel = "前往系统设置",
            onPrimary = {
                showMicPermissionSettingsDialog = false
                permController.openAppDetailsSettings(context, controller)
            },
            secondaryLabel = "取消",
            onSecondary = { showMicPermissionSettingsDialog = false },
        )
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
                controller.releaseAllRemoteInput()
                onExit()
            },
            secondaryLabel = "继续操控",
            onSecondary = { showExitConfirm = false },
        )
    }

    if (controller.authChallengeRequired) {
        val shownTicket = controller.assistTicket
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
            primaryEnabled = shownTicket != null && !controller.assistSubmitting && assistCodeDraft.trim().isNotEmpty(),
            onPrimary = {
                val cleaned = assistCodeDraft.trim()
                if (controller.submitAssistPrompt(shownTicket, cleaned)) assistCodeDraft = ""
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
    targetName: String,
    isConnected: Boolean,
    hasFirstVideoFrame: Boolean,
    statusText: String,
    firstFrameStallReason: String? = null,
    isDormantSuspended: Boolean = false,
    isAutoResuming: Boolean = false,
    onResumeFromDormant: () -> Unit = {},
    videoAspect: Float,
    zoomScale: Float,
    panOffset: Offset,
    keyboardPanY: Float = 0f,
    imeVisible: Boolean = false,
    cursorX: Float,
    cursorY: Float,
    onCursorMoved: (Float, Float) -> Unit,
    onKeyboardAnchor: (Float) -> Unit,
    onTransforming: () -> Unit,
    onZoomPanChanged: (Float, Offset) -> Unit,
    onDecoderAspectChanged: (Float) -> Unit,
    onSurfaceReady: (H264SurfaceDecoder) -> Unit,
    onSurfaceDestroyed: (H264SurfaceDecoder?) -> Unit,
    onFirstFrameReady: (H264SurfaceDecoder) -> Unit,
    middleButtonHeld: Boolean = false,
    onOpenKeyboard: () -> Unit = {},
    onInteraction: () -> Unit = {},
    onReconnect: () -> Unit = {},
    onManualUnlock: (() -> Unit)? = null,
    onExit: () -> Unit,
) {
    val context = LocalContext.current
    val density = LocalDensity.current
    val haptics = LocalHapticFeedback.current
    var localSize by remember { mutableStateOf(IntSize(1, 1)) }
    var activeDragSelect by remember { mutableStateOf(false) }
    var longPressProgress by remember { mutableFloatStateOf(0f) }
    var longPressScreenPos by remember { mutableStateOf(Offset.Unspecified) }
    var tapRipplePos by remember { mutableStateOf(Offset.Unspecified) }
    var tapRippleSeq by remember { mutableIntStateOf(0) }
    val tapRippleAnim = remember { Animatable(1f) }
    var dragConfirmPos by remember { mutableStateOf(Offset.Unspecified) }
    var dragConfirmSeq by remember { mutableIntStateOf(0) }
    val dragConfirmAnim = remember { Animatable(1f) }
    var lastDragFingerScreenPos by remember { mutableStateOf(Offset.Unspecified) }
    var touchTapIbeamCheckSeq by remember { mutableIntStateOf(0) }
    var showSmartInputPill by remember { mutableStateOf(false) }

    LaunchedEffect(tapRippleSeq) {
        if (tapRippleSeq > 0) {
            tapRippleAnim.snapTo(0f)
            tapRippleAnim.animateTo(1f, animationSpec = tween(240, easing = LinearEasing))
        }
    }
    LaunchedEffect(dragConfirmSeq) {
        if (dragConfirmSeq > 0) {
            dragConfirmAnim.snapTo(0f)
            dragConfirmAnim.animateTo(1f, animationSpec = tween(300, easing = LinearEasing))
        }
    }
    LaunchedEffect(touchTapIbeamCheckSeq, controller.cursorShapeId, controller.showKeyboard, imeVisible, controller.viewOnly) {
        if (controller.showKeyboard || imeVisible || controller.viewOnly) {
            showSmartInputPill = false
            return@LaunchedEffect
        }
        if (touchTapIbeamCheckSeq > 0) {
            if (controller.cursorShapeId != 1) {
                delay(160L)
            }
            if (controller.cursorShapeId == 1 && !controller.showKeyboard && !imeVisible && !controller.viewOnly) {
                showSmartInputPill = true
                delay(4_000L)
                showSmartInputPill = false
            } else {
                showSmartInputPill = false
            }
        }
    }

    val lockedGameMouse = controller.externalMouseMode == ExternalMouseMode.GAME_RELATIVE_LOCKED &&
        controller.externalMousePointerCaptured
    val showVirtualArrow = !controller.viewOnly && !controller.isPipMode && !controller.cameraCapturing && !lockedGameMouse &&
        ((controller.inputMode == ControlInputMode.MOUSE_POINTER) || controller.virtualMouseInTouch || controller.precisionPointerMode || controller.externalMousePointerActive)

    val curCursorX by rememberUpdatedState(cursorX)
    val curCursorY by rememberUpdatedState(cursorY)
    val curOnKeyboardAnchor by rememberUpdatedState(onKeyboardAnchor)
    val curOnTransforming by rememberUpdatedState(onTransforming)
    val curZoom by rememberUpdatedState(zoomScale)
    val curPan by rememberUpdatedState(panOffset)
    val curKeyboardPanY by rememberUpdatedState(keyboardPanY)
    val curAspect by rememberUpdatedState(videoAspect.coerceIn(0.3f, 4.0f))
    val curLocalSize by rememberUpdatedState(localSize)
    val curOnInteraction by rememberUpdatedState(onInteraction)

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

    fun isInsideVideoContent(pt: Offset): Boolean {
        val sz = curLocalSize
        val bw = sz.width.coerceAtLeast(1).toFloat()
        val bh = sz.height.coerceAtLeast(1).toFloat()
        val z = curZoom.coerceAtLeast(1f)
        val unzoomedX = (pt.x - bw * 0.5f - curPan.x) / z + bw * 0.5f
        val unzoomedY = (pt.y - bh * 0.5f - (curPan.y + curKeyboardPanY)) / z + bh * 0.5f
        val rect = computeFittedVideoRect(sz, curAspect)
        val bezelTolPx = with(density) { 6.dp.toPx() } / z
        return unzoomedX >= (rect[0] - bezelTolPx) &&
            unzoomedX <= (rect[0] + rect[2] + bezelTolPx) &&
            unzoomedY >= (rect[1] - bezelTolPx) &&
            unzoomedY <= (rect[1] + rect[3] + bezelTolPx)
    }

    fun mapTouchToDesktop(pt: Offset, panOverride: Offset = curPan): Pair<Float, Float> {
        val sz = curLocalSize
        val bw = sz.width.coerceAtLeast(1).toFloat()
        val bh = sz.height.coerceAtLeast(1).toFloat()
        val z = curZoom.coerceAtLeast(1f)
        val unzoomedX = (pt.x - bw * 0.5f - panOverride.x) / z + bw * 0.5f
        val unzoomedY = (pt.y - bh * 0.5f - (panOverride.y + curKeyboardPanY)) / z + bh * 0.5f
        val rect = computeFittedVideoRect(sz, curAspect)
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
        val sz = curLocalSize
        val bw = sz.width.coerceAtLeast(1).toFloat()
        val bh = sz.height.coerceAtLeast(1).toFloat()
        val rect = computeFittedVideoRect(sz, curAspect)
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
        val sz = curLocalSize
        if (z <= 1.01f || sz.width <= 1 || sz.height <= 1) return cnx to cny
        val bw = sz.width.toFloat()
        val bh = sz.height.toFloat()
        val rect = computeFittedVideoRect(sz, curAspect)
        val vis = computeVisibleVideoScreenBounds(sz, curAspect, z, pan, kbPanY)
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
                val sz = curLocalSize
                val bw = sz.width.coerceAtLeast(1).toFloat()
                val bh = sz.height.coerceAtLeast(1).toFloat()
                val rect = computeFittedVideoRect(sz, curAspect)
                val vis = computeVisibleVideoScreenBounds(sz, curAspect, z, livePan, curKeyboardPanY)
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
                    // Keep remote cursor synced with stationary finger during zoomed direct-touch edge drag
                    if (activeDragSelect && lastDragFingerScreenPos != Offset.Unspecified &&
                        controller.inputMode == ControlInputMode.TOUCH && !controller.precisionPointerMode
                    ) {
                        val (rawNx, rawNy) = mapTouchToDesktop(lastDragFingerScreenPos, panOverride = nextPan)
                        val (cnx, cny) = clampCursorToVisibleDesktop(rawNx, rawNy, z, nextPan, curKeyboardPanY)
                        onCursorMoved(cnx, cny)
                        controller.nativeClient.sendMouseAbs(cnx, cny)
                    }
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
    val wantPointerCapture = isConnected && hasFirstVideoFrame && !controller.viewOnly &&
        !controller.showDrawer && !controller.showKeyboard && !controller.showKeymapEditor &&
        !controller.annotateMode && !controller.isPipMode && !controller.authChallengeRequired &&
        controller.connectedMouseName != "无" &&
        controller.externalMouseMode == ExternalMouseMode.GAME_RELATIVE_LOCKED
    val curWantPointerCapture by rememberUpdatedState(wantPointerCapture)
    val captureViewRef = remember { java.util.concurrent.atomic.AtomicReference<TextureView?>(null) }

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
                controller.externalMouseMode,
                controller.externalMousePointerCaptured,
                controller.viewOnly,
                controller.showDrawer,
                controller.showKeyboard,
                controller.showKeymapEditor,
                controller.annotateMode,
                controller.isPipMode,
                controller.authChallengeRequired,
                isConnected,
                hasFirstVideoFrame,
            ) {
                val desktopMouseEnabled = isConnected && hasFirstVideoFrame && !controller.viewOnly &&
                    !controller.showDrawer && !controller.showKeyboard && !controller.showKeymapEditor &&
                    !controller.annotateMode && !controller.isPipMode && !controller.authChallengeRequired &&
                    controller.externalMouseMode != ExternalMouseMode.DISABLED &&
                    !(controller.externalMouseMode == ExternalMouseMode.GAME_RELATIVE_LOCKED && controller.externalMousePointerCaptured)
                var prevButtons = 0
                var lastNx = 0.5f
                var lastNy = 0.5f
                val btnMapping = arrayOf(1 to 1, 2 to 2, 4 to 3, 8 to 4, 16 to 5)

                fun syncButtons(b: androidx.compose.ui.input.pointer.PointerButtons, inside: Boolean, nx: Float, ny: Float) {
                    var mask = 0
                    if (b.isPrimaryPressed) mask = mask or 1
                    if (b.isSecondaryPressed) mask = mask or 2
                    if (b.isTertiaryPressed) mask = mask or 4
                    if (b.isBackPressed) mask = mask or 8
                    if (b.isForwardPressed) mask = mask or 16
                    val diff = mask xor prevButtons
                    if (diff == 0) return
                    var nextHeld = prevButtons
                    for ((bit, code) in btnMapping) {
                        if ((diff and bit) != 0) {
                            val pressed = (mask and bit) != 0
                            if (pressed && !inside) continue
                            if (pressed) {
                                nextHeld = nextHeld or bit
                            } else {
                                nextHeld = nextHeld and bit.inv()
                            }
                            if (!controller.externalMousePointerActive) {
                                controller.externalMousePointerActive = true
                            }
                            curOnInteraction()
                            onCursorMoved(nx, ny)
                            controller.nativeClient.sendMouseButtonAt(nx, ny, code, pressed)
                            if (code == 1 && !pressed) {
                                controller.consumeFullscreenWindowToggle(nx, ny)
                            }
                        }
                    }
                    prevButtons = nextHeld
                }

                try {
                    awaitPointerEventScope {
                        while (true) {
                            val event = awaitPointerEvent(PointerEventPass.Initial)
                            val mouseChange = event.changes.firstOrNull { it.type == PointerType.Mouse }
                            if (mouseChange == null) {
                                if (event.type == PointerEventType.Press && controller.externalMousePointerActive) {
                                    controller.externalMousePointerActive = false
                                }
                                continue
                            }
                            if (!desktopMouseEnabled) continue
                            val pos = mouseChange.position
                            val inside = isInsideVideoContent(pos)
                            val (nx, ny) = mapTouchToDesktop(pos)
                            lastNx = nx
                            lastNy = ny
                            when (event.type) {
                                PointerEventType.Enter, PointerEventType.Move -> {
                                    syncButtons(event.buttons, inside, nx, ny)
                                    if (inside || prevButtons != 0) {
                                        if (!controller.externalMousePointerActive) {
                                            controller.externalMousePointerActive = true
                                        }
                                        onCursorMoved(nx, ny)
                                        controller.nativeClient.sendMouseAbs(nx, ny)
                                        if (prevButtons != 0) {
                                            for (ch in event.changes) {
                                                if (ch.type == PointerType.Mouse) ch.consume()
                                            }
                                        }
                                    }
                                }
                                PointerEventType.Scroll -> {
                                    if (inside) {
                                        var scrollX = 0f
                                        var scrollY = 0f
                                        for (ch in event.changes) {
                                            if (ch.type == PointerType.Mouse) {
                                                scrollX += ch.scrollDelta.x
                                                scrollY += ch.scrollDelta.y
                                                ch.consume()
                                            }
                                        }
                                        val dx = (scrollX * 120f).roundToInt()
                                        val dy = (-scrollY * 120f).roundToInt()
                                        if (dx != 0 || dy != 0) {
                                            curOnInteraction()
                                            controller.nativeClient.sendMouseWheel(dx, dy)
                                        }
                                    }
                                }
                                PointerEventType.Press, PointerEventType.Release -> {
                                    if (event.type == PointerEventType.Press && inside && curWantPointerCapture) {
                                        captureViewRef.get()?.let { tv ->
                                            if (!tv.hasPointerCapture() && tv.hasWindowFocus()) {
                                                tv.requestFocus()
                                                tv.requestPointerCapture()
                                            }
                                        }
                                    }
                                    syncButtons(event.buttons, inside, nx, ny)
                                    if (inside || prevButtons != 0) {
                                        for (ch in event.changes) {
                                            if (ch.type == PointerType.Mouse) ch.consume()
                                        }
                                    }
                                }
                                else -> Unit
                            }
                        }
                    }
                } finally {
                    if (prevButtons != 0) {
                        for ((bit, code) in btnMapping) {
                            if ((prevButtons and bit) != 0) {
                                controller.nativeClient.sendMouseButtonAt(lastNx, lastNy, code, false)
                            }
                        }
                        prevButtons = 0
                    }
                }
            }
            .pointerInput(
                controller.inputMode,
                controller.viewOnly,
                controller.pinchZoomEnabled,
                controller.tabletTouchMode,
                controller.precisionPointerMode,
                controller.touchLongPressRightClick,
                controller.fullscreenWindowGuideActive,
                controller.inputEpoch,
                controller.authChallengeRequired,
                controller.keymapEnabled,
                controller.showKeyboard,
                controller.annotateMode,
                controller.isPipMode,
                isConnected,
                hasFirstVideoFrame,
            ) {
                if (!isConnected || !hasFirstVideoFrame || controller.authChallengeRequired || controller.annotateMode || controller.isPipMode) return@pointerInput
                // The inertia and long-press jobs end with this input mode, even
                // when a panel or lifecycle transition cancels awaitEachGesture.
                val scope = kotlinx.coroutines.CoroutineScope(kotlinx.coroutines.currentCoroutineContext())
                val tapSlopPx = with(density) { 12.dp.toPx() }
                val longPressSlopPx = with(density) { 12.dp.toPx() }
                val directScrollSlopPx = with(density) { 8.dp.toPx() }
                val twoFingerTapSlopPx = with(density) { 14.dp.toPx() }
                val threeFingerHoldSlopPx = with(density) { 18.dp.toPx() }
                val threeFingerTapSlopPx = with(density) { 16.dp.toPx() }
                val twoFingerScrollDeadzonePx = with(density) { 12.dp.toPx() }
                val scrollStepPx = with(density) { 9.5.dp.toPx() }
                val doubleTapDragSlopPx = with(density) { 8.dp.toPx() }
                val doubleTapDistPx = with(density) { 20.dp.toPx() }
                val contaminationSlopPx = with(density) { 10.dp.toPx() }
                val tremorDeadzonePx = with(density) { 0.35.dp.toPx() }
                val tremorGuardSpanPx = with(density) { 3.5.dp.toPx() }
                val pointerTapSlopPx = with(density) { 6.dp.toPx() }
                val minInertiaStartPxPerSec = with(density) { 180.dp.toPx() }
                val minInertiaStopPxPerSec = with(density) { 32.dp.toPx() }
                var lastTapUpMs = 0L
                var lastTapUpPos = Offset.Unspecified
                var lastTapTarget = Offset.Unspecified
                var scrollInertiaJob: Job? = null

                fun launchWheelInertia(initVelX: Float, initVelY: Float) {
                    if (hypot(initVelX, initVelY) < minInertiaStartPxPerSec) return
                    scrollInertiaJob?.cancel()
                    scrollInertiaJob = scope.launch {
                        var vx = initVelX
                        var vy = initVelY
                        var accX = 0f
                        var accY = 0f
                        var prevNanos = 0L
                        while (isActive) {
                            var finished = false
                            withFrameNanos { frameNanos ->
                                val dt = if (prevNanos == 0L) 0.016f else ((frameNanos - prevNanos) / 1_000_000_000f).coerceIn(0.001f, 0.05f)
                                prevNanos = frameNanos
                                val decay = 0.90f.pow(dt * 60f)
                                vx *= decay
                                vy *= decay
                                if (hypot(vx, vy) < minInertiaStopPxPerSec) {
                                    finished = true
                                    return@withFrameNanos
                                }
                                accX += vx * dt
                                accY += vy * dt
                                var wx = 0
                                var wy = 0
                                if (abs(accY) >= scrollStepPx) {
                                    val ticks = (accY / scrollStepPx).toInt()
                                    // Natural touch scroll: pulling fingers DOWN (>0) -> +ticks*40 (content moves down)
                                    wy = ticks * 40
                                    accY -= ticks * scrollStepPx
                                }
                                if (abs(accX) >= scrollStepPx) {
                                    val ticks = (accX / scrollStepPx).toInt()
                                    wx = -ticks * 40
                                    accX -= ticks * scrollStepPx
                                }
                                if (wx != 0 || wy != 0) {
                                    controller.nativeClient.sendMouseWheel(wx, wy)
                                }
                            }
                            if (finished) break
                        }
                    }
                }

                awaitEachGesture {
                    val down = awaitFirstDown(requireUnconsumed = false)
                    // External hardware mice are handled exclusively by the desktop/captured mouse pipeline;
                    // never let mouse clicks double-fire or fight with touch/trackpad gestures (even in DISABLED mode).
                    if (down.type == PointerType.Mouse) {
                        return@awaitEachGesture
                    }
                    if (curWantPointerCapture && !controller.externalMousePointerCaptured) {
                        captureViewRef.get()?.let { tv ->
                            if (!tv.hasPointerCapture() && tv.hasWindowFocus()) {
                                tv.requestFocus()
                                tv.requestPointerCapture()
                            }
                        }
                    }
                    curOnInteraction()
                    controller.canvasExtraTouchActive.value = true
                    fingerActiveOnStage = false
                    panVelX = 0f
                    panVelY = 0f
                    edgeCoastActive = false
                    lastDragFingerScreenPos = Offset.Unspecified
                    scrollInertiaJob?.cancel()
                    scrollInertiaJob = null

                    val startedInPrecisionMode =
                        controller.inputMode == ControlInputMode.TOUCH && controller.precisionPointerMode
                    val startedInMousePointer = controller.inputMode == ControlInputMode.MOUSE_POINTER
                    val startedInPointerLikeMode = startedInMousePointer || startedInPrecisionMode
                    val startedInDirectTouch =
                        controller.inputMode == ControlInputMode.TOUCH && !controller.precisionPointerMode
                    val isTabletDirectTouch = startedInDirectTouch && controller.tabletTouchMode
                    val mouseSequence = controller.mouseSequence
                    val heldAtStart = controller.anyMouseHeld
                    fun buttonOwnsGesture() = heldAtStart || controller.anyMouseHeld || controller.mouseSequence != mouseSequence
                    val downPos = down.position
                    val downInsideVideo = isInsideVideoContent(downPos)

                    // Accumulate in gesture space. Recomposition can lag several pointer events.
                    var pinchZ = curZoom
                    var pinchPan = curPan
                    val stableScale = StablePinchScale(pinchZ)
                    val jitterPx = with(density) { 0.6.dp.toPx() }
                    val stableX = PinchTranslation(jitterPx)
                    val stableY = PinchTranslation(jitterPx)
                    fun applyPinch(factor: Float, center: Offset, pan: Offset) {
                        if (center == Offset.Unspecified || !factor.isFinite() || factor <= 0f) return
                        curOnTransforming()
                        val next = stableScale.update(factor)
                        val delta = Offset(stableX.update(pan.x), stableY.update(pan.y))
                        if (next == pinchZ && delta == Offset.Zero) return
                        val ratio = next / pinchZ
                        val sz = curLocalSize
                        val anchor = center - Offset(sz.width / 2f, sz.height / 2f + curKeyboardPanY)
                        pinchPan = if (next == 1f) Offset.Zero else clampPanOffset(
                            anchoredPan(anchor, pinchPan, delta, ratio), next,
                        )
                        pinchZ = next
                        onZoomPanChanged(next, pinchPan)
                    }

                    if (isTabletDirectTouch && !controller.viewOnly) {
                        val slotMap = LinkedHashMap<Long, Int>()
                        val lastCoords = HashMap<Int, Pair<Float, Float>>()
                        fun allocSlot(): Int? {
                            for (s in 0 until 5) {
                                if (!slotMap.containsValue(s)) return s
                            }
                            return null
                        }
                        try {
                            if (downInsideVideo) {
                                val (nx, ny) = mapTouchToDesktop(downPos)
                                slotMap[down.id.value] = 0
                                lastCoords[0] = nx to ny
                                onCursorMoved(nx, ny)
                                controller.nativeClient.sendTouchFrame(
                                    intArrayOf(0),
                                    byteArrayOf(1), // 1 = Down
                                    floatArrayOf(nx),
                                    floatArrayOf(ny),
                                )
                            }
                            down.consume()
                            var nativeTap = downInsideVideo
                            var tabletPinch = PinchAccumulator()
                            var tabletPan = Offset.Zero
                            var tabletViewportPan = false
                            while (true) {
                                val event = awaitPointerEvent()
                                val contacts = event.changes.count { it.pressed }
                                if (event.changes.size != 1 || event.changes.any {
                                        it.id != down.id || (it.position - downPos).getDistance() > tapSlopPx
                                    }) nativeTap = false
                                if ((controller.pinchZoomEnabled || pinchZ > 1.01f) && contacts == 2) {
                                    val wasActive = tabletPinch.active || tabletViewportPan
                                    val step = event.calculatePan()
                                    tabletPan += step
                                    val factor = if (controller.pinchZoomEnabled) tabletPinch.update(event.calculateZoom()) else null
                                    if (pinchZ > 1.01f && tabletPan.getDistance() >= twoFingerScrollDeadzonePx) {
                                        tabletViewportPan = true
                                    }
                                    if ((factor != null || tabletViewportPan) && !wasActive) {
                                        // Cancel remote contacts before the local viewport takes ownership.
                                        val slots = slotMap.values.toIntArray()
                                        if (slots.isNotEmpty()) controller.nativeClient.sendTouchFrame(
                                            slots, ByteArray(slots.size) { 4 },
                                            FloatArray(slots.size) { lastCoords.getValue(slots[it]).first },
                                            FloatArray(slots.size) { lastCoords.getValue(slots[it]).second },
                                        )
                                        slotMap.clear()
                                        lastCoords.clear()
                                    }
                                    if (factor != null || tabletViewportPan) applyPinch(factor ?: 1f, event.calculateCentroid(), step)
                                } else if (!tabletPinch.active && !tabletViewportPan) {
                                    tabletPan = Offset.Zero
                                    tabletPinch = PinchAccumulator()
                                }
                                if (tabletPinch.active || tabletViewportPan) {
                                    event.changes.forEach { it.consume() }
                                    if (contacts == 0) break
                                    continue
                                }
                                val ids = ArrayList<Int>(event.changes.size)
                                val phases = ArrayList<Byte>(event.changes.size)
                                val xs = ArrayList<Float>(event.changes.size)
                                val ys = ArrayList<Float>(event.changes.size)
                                val toRemove = ArrayList<Long>()
                                var anyPressed = false

                                for (ch in event.changes) {
                                    val pid = ch.id.value
                                    if (ch.pressed) anyPressed = true
                                    when {
                                        ch.changedToDown() -> {
                                            if (isInsideVideoContent(ch.position)) {
                                                val slot = slotMap[pid] ?: allocSlot()
                                                if (slot != null) {
                                                    slotMap[pid] = slot
                                                    val (nx, ny) = mapTouchToDesktop(ch.position)
                                                    lastCoords[slot] = nx to ny
                                                    ids.add(slot); phases.add(1); xs.add(nx); ys.add(ny)
                                                }
                                            }
                                        }
                                        ch.pressed -> {
                                            val slot = slotMap[pid]
                                            if (slot != null) {
                                                val (nx, ny) = mapTouchToDesktop(ch.position)
                                                lastCoords[slot] = nx to ny
                                                ids.add(slot); phases.add(2); xs.add(nx); ys.add(ny)
                                            }
                                        }
                                        ch.changedToUp() -> {
                                            val slot = slotMap[pid]
                                            if (slot != null) {
                                                val (nx, ny) = mapTouchToDesktop(ch.position)
                                                lastCoords[slot] = nx to ny
                                                if (nativeTap) {
                                                    curOnKeyboardAnchor(ny)
                                                    controller.consumeFullscreenWindowToggle(nx, ny)
                                                }
                                                ids.add(slot); phases.add(3); xs.add(nx); ys.add(ny)
                                                toRemove.add(pid)
                                            }
                                        }
                                        else -> {
                                            val slot = slotMap[pid]
                                            if (slot != null) {
                                                val (lx, ly) = lastCoords[slot] ?: mapTouchToDesktop(ch.position)
                                                ids.add(slot); phases.add(4); xs.add(lx); ys.add(ly)
                                                toRemove.add(pid)
                                            }
                                        }
                                    }
                                    ch.consume()
                                }

                                if (ids.isNotEmpty()) {
                                    controller.nativeClient.sendTouchFrame(
                                        ids.toIntArray(),
                                        phases.toByteArray(),
                                        xs.toFloatArray(),
                                        ys.toFloatArray(),
                                    )
                                }
                                for (pid in toRemove) {
                                    slotMap.remove(pid)?.let { lastCoords.remove(it) }
                                }
                                if (!anyPressed) break
                            }
                        } finally {
                            controller.canvasExtraTouchActive.value = false
                            if (slotMap.isNotEmpty()) {
                                val ids = IntArray(slotMap.size)
                                val phases = ByteArray(slotMap.size) { 4 } // 4 = Cancel
                                val xs = FloatArray(slotMap.size)
                                val ys = FloatArray(slotMap.size)
                                var idx = 0
                                for (slot in slotMap.values) {
                                    val (lx, ly) = lastCoords[slot] ?: (0.5f to 0.5f)
                                    ids[idx] = slot
                                    xs[idx] = lx
                                    ys[idx] = ly
                                    idx++
                                }
                                controller.nativeClient.sendTouchFrame(ids, phases, xs, ys)
                                slotMap.clear()
                                lastCoords.clear()
                            }
                        }
                        return@awaitEachGesture
                    }

                    // Branch B: Phone Direct Touch / Precision Pointer / Mouse Pointer
                    val downTime = down.uptimeMillis
                    var eventTime = downTime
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
                    val chordStarts = mutableMapOf(down.id to down.position)
                    var multiTouchSyncDeltaMs = 0L
                    var twoFingerDownCentroid = Offset.Unspecified
                    var twoFingerMaxNetDispPx = 0f
                    val pinch = PinchAccumulator()
                    var twoFingerMode = 0 // 0=undecided, 1=pinch, 2=scrollOrPan
                    var twoFingerScrollUnlocked = false
                    var twoFingerScrollAnchored = false
                    var lastTwoFingerCentroid = Offset.Unspecified
                    var oneFingerScrollActive = false
                    var oneFingerScrollAnchored = false
                    var oneFingerViewportPanActive = false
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

                    fun setCanvasDragHeld(held: Boolean, x: Float, y: Float) {
                        if (held == dragButtonHeld) return
                        dragButtonHeld = held
                        activeDragSelect = held
                        if (!held) lastDragFingerScreenPos = Offset.Unspecified
                        controller.mouseButton(1, held, x, y)
                    }

                    val threeFinger = ThreeFingerGestureTracker(
                        holdSlopPx = threeFingerHoldSlopPx,
                        tapSlopPx = threeFingerTapSlopPx,
                    )
                    threeFinger.onFirstDown(down.id.value, downPos.x, downPos.y, downTime)
                    var threeFingerCentroid = Offset.Unspecified
                    var threeFingerHoldJob: Job? = null
                    fun cancelThreeFingerHold() {
                        threeFingerHoldJob?.cancel()
                        threeFingerHoldJob = null
                    }
                    fun fireThreeFingerRightClick() {
                        if (controller.viewOnly || buttonOwnsGesture()) return
                        val centroid = threeFingerCentroid
                        val (cx, cy) = if (startedInDirectTouch && centroid != Offset.Unspecified) {
                            if (!isInsideVideoContent(centroid)) return
                            mapTouchToDesktop(centroid)
                        } else {
                            liveCursorX to liveCursorY
                        }
                        liveCursorX = cx
                        liveCursorY = cy
                        onCursorMoved(cx, cy)
                        if (centroid != Offset.Unspecified && startedInDirectTouch) {
                            dragConfirmPos = centroid
                            dragConfirmSeq++
                        }
                        RemoteHaptics.medium(context, controller.keyClickHaptic)
                        controller.mouseButton(2, true, cx, cy)
                        controller.mouseButton(2, false, cx, cy)
                    }

                    // Spatially-validated double-tap-and-hold in Phone Direct Touch & Pointer/Precision-Pointer modes
                    val isPotentialDoubleTapHold = !buttonOwnsGesture() &&
                        (!startedInDirectTouch || downInsideVideo) &&
                        lastTapUpPos != Offset.Unspecified &&
                        matchesSecondTap(downTime - lastTapUpMs, (downPos - lastTapUpPos).getDistance(), doubleTapDistPx)

                    // In Phone Direct Touch, compute desktop anchor on down WITHOUT eagerly sending sendMouseAbs
                    // so multi-touch pinch/scroll/2-finger-tap never warps the remote cursor!
                    if (!controller.viewOnly && startedInDirectTouch && downInsideVideo) {
                        val (nx, ny) = if (isPotentialDoubleTapHold && lastTapTarget != Offset.Unspecified) {
                            lastTapTarget.x to lastTapTarget.y
                        } else mapTouchToDesktop(downPos)
                        liveCursorX = nx
                        liveCursorY = ny
                        tapAnchorX = nx
                        tapAnchorY = ny
                    }

                    // Stationary long-press / double-tap-hold timers (strictly using straight-line maxDispFromDownPx)
                    lastTapUpPos = Offset.Unspecified
                    var longPressJob: Job? = null
                    longPressProgress = 0f
                    longPressScreenPos = Offset.Unspecified
                    if (!controller.viewOnly && !buttonOwnsGesture() && (!startedInDirectTouch || downInsideVideo)) {
                        longPressJob = scope.launch {
                            if (isPotentialDoubleTapHold) {
                                delay(120L)
                                if (
                                    !multiTouch &&
                                    !dragButtonHeld &&
                                    !oneFingerScrollActive &&
                                    !oneFingerViewportPanActive &&
                                    !controller.viewOnly &&
                                    !buttonOwnsGesture() &&
                                    activePointerCount == 1 &&
                                    maxDispFromDownPx <= longPressSlopPx
                                ) {
                                    longPressFired = true
                                    lastDragFingerScreenPos = downPos
                                    RemoteHaptics.medium(context, controller.keyClickHaptic)
                                    onCursorMoved(tapAnchorX, tapAnchorY)
                                    setCanvasDragHeld(true, tapAnchorX, tapAnchorY)
                                }
                            } else if (startedInMousePointer) {
                                // Mouse pointer mode: >=240ms stationary hold -> Left Button Down (drag)
                                delay(90L)
                                val holdStart = android.os.SystemClock.uptimeMillis()
                                val rampDur = 150L // 90 + 150 = 240ms total
                                while (true) {
                                    if (
                                        multiTouch ||
                                        dragButtonHeld ||
                                        controller.viewOnly ||
                                        buttonOwnsGesture() ||
                                        activePointerCount != 1 ||
                                        maxDispFromDownPx > longPressSlopPx
                                    ) {
                                        longPressProgress = 0f
                                        return@launch
                                    }
                                    val elapsed = android.os.SystemClock.uptimeMillis() - holdStart
                                    longPressProgress = (elapsed.toFloat() / rampDur.toFloat()).coerceIn(0f, 1f)
                                    if (elapsed >= rampDur) break
                                    delay(16L)
                                }
                                if (
                                    !multiTouch &&
                                    !dragButtonHeld &&
                                    !controller.viewOnly &&
                                    !buttonOwnsGesture() &&
                                    activePointerCount == 1 &&
                                    maxDispFromDownPx <= longPressSlopPx
                                ) {
                                    longPressProgress = 0f
                                    longPressFired = true
                                    haptics.performHapticFeedback(HapticFeedbackType.LongPress)
                                    setCanvasDragHeld(true, liveCursorX, liveCursorY)
                                } else {
                                    longPressProgress = 0f
                                }
                            } else {
                                // Direct touch / precision pointer single-finger stationary hold:
                                // default = left-button drag; optional drawer toggle = right-click.
                                delay(100L)
                                val holdStart = android.os.SystemClock.uptimeMillis()
                                val rampDur = 280L // 100 + 280 = 380ms total
                                while (true) {
                                    if (
                                        multiTouch ||
                                        dragButtonHeld ||
                                        oneFingerScrollActive ||
                                        oneFingerViewportPanActive ||
                                        controller.viewOnly ||
                                        buttonOwnsGesture() ||
                                        activePointerCount != 1 ||
                                        maxDispFromDownPx > longPressSlopPx
                                    ) {
                                        longPressProgress = 0f
                                        longPressScreenPos = Offset.Unspecified
                                        return@launch
                                    }
                                    val elapsed = android.os.SystemClock.uptimeMillis() - holdStart
                                    longPressScreenPos = downPos
                                    longPressProgress = (elapsed.toFloat() / rampDur.toFloat()).coerceIn(0f, 1f)
                                    if (elapsed >= rampDur) break
                                    delay(16L)
                                }
                                if (
                                    !multiTouch &&
                                    !dragButtonHeld &&
                                    !oneFingerScrollActive &&
                                    !oneFingerViewportPanActive &&
                                    !controller.viewOnly &&
                                    !buttonOwnsGesture() &&
                                    activePointerCount == 1 &&
                                    maxDispFromDownPx <= longPressSlopPx
                                ) {
                                    dragConfirmPos = downPos
                                    dragConfirmSeq++
                                    longPressProgress = 0f
                                    longPressScreenPos = Offset.Unspecified
                                    longPressFired = true
                                    liveCursorX = tapAnchorX
                                    liveCursorY = tapAnchorY
                                    RemoteHaptics.medium(context, controller.keyClickHaptic)
                                    onCursorMoved(liveCursorX, liveCursorY)
                                    if (startedInDirectTouch && controller.touchLongPressRightClick) {
                                        controller.mouseButton(2, true, liveCursorX, liveCursorY)
                                        controller.mouseButton(2, false, liveCursorX, liveCursorY)
                                    } else {
                                        lastDragFingerScreenPos = downPos
                                        setCanvasDragHeld(true, liveCursorX, liveCursorY)
                                    }
                                } else {
                                    longPressProgress = 0f
                                    longPressScreenPos = Offset.Unspecified
                                }
                            }
                        }
                    }

                    try {
                        while (true) {
                            val event = awaitPointerEvent()
                            val active = event.changes.filter { it.pressed }
                            eventTime = event.changes.maxOfOrNull { it.uptimeMillis } ?: eventTime
                            if (!multiTouch && active.size == 1 && active.first().id != down.id) {
                                gestureCancelled = true
                                break
                            }
                            activePointerCount = active.size
                            if (active.isEmpty()) {
                                cancelThreeFingerHold()
                                if (event.changes.none { it.changedToUp() }) {
                                    gestureCancelled = true
                                }
                                if (!multiTouch && !gestureCancelled && dragButtonHeld && startedInDirectTouch) {
                                    val end = event.changes.firstOrNull { it.id == down.id }?.position
                                    if (end != null && maxDispFromDownPx > tremorGuardSpanPx) {
                                        val (nx, ny) = mapTouchToDesktop(end)
                                        liveCursorX = nx
                                        liveCursorY = ny
                                        onCursorMoved(nx, ny)
                                    }
                                }
                                break
                            }

                            if (active.size >= 2) {
                                if (!multiTouch && (dragButtonHeld || oneFingerScrollActive || oneFingerViewportPanActive || maxDispFromDownPx >= contaminationSlopPx)) {
                                    gestureContaminated = true
                                    threeFinger.invalidate()
                                }
                                if (active.size > maxTouchCount) {
                                    if (maxTouchCount >= 2) {
                                        twoFingerDownCentroid = Offset.Unspecified
                                    }
                                    multiTouchSyncDeltaMs = maxOf(
                                        multiTouchSyncDeltaMs,
                                        eventTime - firstTouchDownMs,
                                    )
                                    maxTouchCount = active.size
                                }
                                multiTouch = true
                                fingerActiveOnStage = false
                                panVelX = 0f
                                panVelY = 0f
                                edgeCoastActive = false
                                oneFingerScrollActive = false
                                oneFingerViewportPanActive = false
                                longPressJob?.cancel()
                                longPressProgress = 0f
                                longPressScreenPos = Offset.Unspecified
                                if (dragButtonHeld) {
                                    setCanvasDragHeld(false, liveCursorX, liveCursorY)
                                }

                                for (contact in active) {
                                    val start = chordStarts.getOrPut(contact.id) { contact.position }
                                    if ((contact.position - start).getDistance() > twoFingerTapSlopPx) gestureContaminated = true
                                }

                                if (twoFingerMode != 0 || twoFingerScrollUnlocked) {
                                    threeFinger.invalidate()
                                    cancelThreeFingerHold()
                                }
                                if (active.size == 3) {
                                    val c3 = event.calculateCentroid(useCurrent = true)
                                    if (c3 != Offset.Unspecified) threeFingerCentroid = c3
                                }
                                val tfIds = LongArray(active.size) { active[it].id.value }
                                val tfXs = FloatArray(active.size) { active[it].position.x }
                                val tfYs = FloatArray(active.size) { active[it].position.y }
                                val tfOutcome = threeFinger.onActivePointers(tfIds, tfXs, tfYs, eventTime)
                                if (tfOutcome == ThreeFingerOutcome.HOLD_FIRE) {
                                    cancelThreeFingerHold()
                                    fireThreeFingerRightClick()
                                } else if (
                                    active.size == 3 &&
                                    threeFinger.isArmedForHold &&
                                    threeFingerHoldJob == null &&
                                    !controller.viewOnly &&
                                    !buttonOwnsGesture()
                                ) {
                                    val armWallMs = android.os.SystemClock.uptimeMillis()
                                    val remainingMs = (threeFinger.holdDurationMs - (eventTime - threeFinger.threeFingerStartMs))
                                        .coerceAtLeast(16L)
                                    threeFingerHoldJob = scope.launch {
                                        while (true) {
                                            if (
                                                activePointerCount != 3 ||
                                                !threeFinger.isArmedForHold ||
                                                controller.viewOnly ||
                                                buttonOwnsGesture()
                                            ) {
                                                return@launch
                                            }
                                            if (android.os.SystemClock.uptimeMillis() - armWallMs >= remainingMs) break
                                            delay(16L)
                                        }
                                        if (
                                            activePointerCount == 3 &&
                                            !controller.viewOnly &&
                                            !buttonOwnsGesture() &&
                                            threeFinger.checkHoldTimer(
                                                activeCount = 3,
                                                nowMs = threeFinger.threeFingerStartMs + threeFinger.holdDurationMs,
                                            ) == ThreeFingerOutcome.HOLD_FIRE
                                        ) {
                                            fireThreeFingerRightClick()
                                        }
                                    }
                                } else if (active.size != 3 || !threeFinger.isArmedForHold) {
                                    cancelThreeFingerHold()
                                }

                                if (maxTouchCount >= 3) {
                                    if (twoFingerMode != 0) {
                                        gestureContaminated = true
                                    }
                                    active.forEach { it.consume() }
                                    continue
                                }
                                val zoomChange = event.calculateZoom()
                                val panChange = event.calculatePan()
                                val centroid = event.calculateCentroid(useCurrent = true)
                                if (centroid != Offset.Unspecified) {
                                    if (twoFingerDownCentroid == Offset.Unspecified) {
                                        twoFingerDownCentroid = centroid
                                    }
                                    lastTwoFingerCentroid = centroid
                                    val netDisp = hypot(centroid.x - twoFingerDownCentroid.x, centroid.y - twoFingerDownCentroid.y)
                                    if (netDisp > twoFingerMaxNetDispPx) {
                                        twoFingerMaxNetDispPx = netDisp
                                    }
                                }
                                val pinchFactor = if (controller.pinchZoomEnabled && active.size == 2) {
                                    pinch.update(zoomChange, scrolling = twoFingerMode == 2)
                                } else null
                                if (pinchFactor != null && twoFingerMode != 1) {
                                    twoFingerMode = 1
                                } else if (twoFingerMode == 0 && twoFingerMaxNetDispPx >= twoFingerScrollDeadzonePx) {
                                    twoFingerMode = 2
                                }

                                if (twoFingerMode == 1) {
                                    if (pinchFactor != null) applyPinch(pinchFactor, centroid, panChange)
                                } else if (pinchZ > 1.01f && twoFingerMode == 2) {
                                    // A zoomed desktop always accepts two-finger viewport pan.
                                    curOnTransforming()
                                    val nextPan = clampPanOffset(pinchPan + panChange, pinchZ)
                                    pinchPan = nextPan
                                    panVelX = 0f
                                    panVelY = 0f
                                    edgeCoastActive = false
                                    onZoomPanChanged(pinchZ, nextPan)
                                    val (cnx, cny) = clampCursorToVisibleDesktop(curCursorX, curCursorY, pinchZ, nextPan, curKeyboardPanY)
                                    liveCursorX = cnx
                                    liveCursorY = cny
                                    onCursorMoved(cnx, cny)
                                } else if (!controller.viewOnly && twoFingerMode == 2) {
                                    // At fit scale the remote page owns scrolling.
                                    twoFingerScrollUnlocked = true
                                    if (!twoFingerScrollAnchored && startedInDirectTouch && lastTwoFingerCentroid != Offset.Unspecified) {
                                        twoFingerScrollAnchored = true
                                        val (sx, sy) = mapTouchToDesktop(lastTwoFingerCentroid)
                                        liveCursorX = sx
                                        liveCursorY = sy
                                        controller.nativeClient.sendMouseAbs(sx, sy)
                                    }
                                    val nowMs = android.os.SystemClock.uptimeMillis()
                                    val dtS = ((nowMs - lastScrollTsMs).coerceIn(4L, 60L)) / 1000f
                                    lastScrollTsMs = nowMs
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
                                        // Natural scroll: pulling fingers DOWN (>0) -> +ticks*40 (content moves down with fingers)
                                        wy = ticks * 40
                                        scrollAccumY -= ticks * scrollStepPx
                                    }
                                    if (abs(scrollAccumX) >= scrollStepPx) {
                                        val ticks = (scrollAccumX / scrollStepPx).toInt()
                                        wx = -ticks * 40
                                        scrollAccumX -= ticks * scrollStepPx
                                    }
                                    if (wx != 0 || wy != 0) {
                                        controller.nativeClient.sendMouseWheel(wx, wy)
                                    }
                                }
                                active.forEach { it.consume() }
                            } else if (multiTouch) {
                                cancelThreeFingerHold()
                                val pt = active[0]
                                threeFinger.onActivePointers(
                                    ids = longArrayOf(pt.id.value),
                                    xs = floatArrayOf(pt.position.x),
                                    ys = floatArrayOf(pt.position.y),
                                    timeMs = eventTime,
                                )
                                pt.consume()
                            } else if (!controller.viewOnly) {
                                // Letterbox black-bar guard in Phone Direct Touch: ignore single-finger moves started outside video
                                if (startedInDirectTouch && !downInsideVideo) {
                                    active[0].consume()
                                    continue
                                }
                                val cur = active[0].position
                                val nowMoveMs = eventTime
                                val dtSec = ((nowMoveMs - prevMoveTimeMs).coerceIn(4L, 50L)) / 1000f
                                prevMoveTimeMs = nowMoveMs
                                val dx = cur.x - prevPos.x
                                val dy = cur.y - prevPos.y
                                val stepPx = hypot(dx, dy)
                                maxDispFromDownPx = maxOf(maxDispFromDownPx, (cur - downPos).getDistance())
                                if (maxDispFromDownPx > longPressSlopPx ||
                                    (startedInPointerLikeMode && maxDispFromDownPx >= pointerTapSlopPx)
                                ) {
                                    longPressJob?.cancel()
                                    longPressProgress = 0f
                                    longPressScreenPos = Offset.Unspecified
                                }
                                if (movedTotalPx < tremorGuardSpanPx && maxDispFromDownPx < tremorGuardSpanPx && stepPx < tremorDeadzonePx) {
                                    active[0].consume()
                                    continue
                                }
                                movedTotalPx += stepPx
                                if (maxDispFromDownPx >= contaminationSlopPx) {
                                    gestureContaminated = true
                                    threeFinger.invalidate()
                                }
                                prevPos = cur

                                if (startedInPointerLikeMode) {
                                    if (!dragButtonHeld && !buttonOwnsGesture() && maxDispFromDownPx < pointerTapSlopPx) {
                                        active[0].consume()
                                        continue
                                    }
                                    fingerActiveOnStage = true
                                    if ((dx < -0.5f && panVelX < 0f) || (dx > 0.5f && panVelX > 0f)) {
                                        panVelX = 0f
                                    }
                                    if ((dy < -0.5f && panVelY < 0f) || (dy > 0.5f && panVelY > 0f)) {
                                        panVelY = 0f
                                    }
                                    if (isPotentialDoubleTapHold && !dragButtonHeld && !buttonOwnsGesture() && maxDispFromDownPx >= doubleTapDragSlopPx) {
                                        longPressJob?.cancel()
                                        longPressProgress = 0f
                                        longPressScreenPos = Offset.Unspecified
                                        RemoteHaptics.medium(context, controller.keyClickHaptic)
                                        setCanvasDragHeld(true, tapAnchorX, tapAnchorY)
                                    }
                                    val rect = computeFittedVideoRect(curLocalSize, curAspect)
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
                                    val gain = if (startedInPrecisionMode) 1f else controller.pointerSpeed * accel
                                    val refSpan = (kotlin.math.sqrt(rect[2] * rect[3]) * curZoom).coerceAtLeast(160f)
                                    val sqrtAspect = kotlin.math.sqrt(curAspect)
                                    val relDx = (dx / (refSpan * sqrtAspect)) * (if (startedInPrecisionMode) 1f else 1.12f)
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
                                    // Phone Direct Touch (`!tabletTouchMode && !precisionPointerMode`):
                                    // - Double-tap & hold-drag -> atomic left-button drag + edge-pan while zoomed
                                    // - External left button held -> direct cursor drag
                                    // - Zoomed (>1.05x) 1-finger swipe -> smooth viewport pan
                                    // - Unzoomed (<=1.05x) 1-finger swipe -> native 1-finger smooth inertial scroll
                                    if (downInsideVideo && (!longPressFired || dragButtonHeld)) {
                                        if (isPotentialDoubleTapHold && !dragButtonHeld && !buttonOwnsGesture() && maxDispFromDownPx >= doubleTapDragSlopPx) {
                                            longPressJob?.cancel()
                                            longPressProgress = 0f
                                            longPressScreenPos = Offset.Unspecified
                                            lastDragFingerScreenPos = cur
                                            RemoteHaptics.medium(context, controller.keyClickHaptic)
                                            onCursorMoved(tapAnchorX, tapAnchorY)
                                            setCanvasDragHeld(true, tapAnchorX, tapAnchorY)
                                        }

                                        if (dragButtonHeld || controller.externalLeftButtonHeld) {
                                            if (dragButtonHeld && maxDispFromDownPx <= tremorGuardSpanPx) {
                                                active[0].consume()
                                                continue
                                            }
                                            fingerActiveOnStage = true
                                            lastDragFingerScreenPos = cur
                                            if ((dx < -0.5f && panVelX < 0f) || (dx > 0.5f && panVelX > 0f)) panVelX = 0f
                                            if ((dy < -0.5f && panVelY < 0f) || (dy > 0.5f && panVelY > 0f)) panVelY = 0f
                                            val (rawNx, rawNy) = mapTouchToDesktop(cur)
                                            val (nx, ny) = clampCursorToVisibleDesktop(rawNx, rawNy, curZoom, curPan, curKeyboardPanY)
                                            liveCursorX = nx
                                            liveCursorY = ny
                                            onCursorMoved(nx, ny)
                                            controller.nativeClient.sendMouseAbs(nx, ny)
                                        } else if (maxDispFromDownPx > directScrollSlopPx) {
                                            longPressJob?.cancel()
                                            longPressProgress = 0f
                                            longPressScreenPos = Offset.Unspecified
                                            if (curZoom > 1.01f && !oneFingerScrollActive) {
                                                // Zoomed 1-finger swipe smoothly pans the viewport
                                                curOnTransforming()
                                                oneFingerViewportPanActive = true
                                                val nextPan = clampPanOffset(pinchPan + Offset(dx, dy), curZoom)
                                                pinchPan = nextPan
                                                panVelX = 0f
                                                panVelY = 0f
                                                edgeCoastActive = false
                                                onZoomPanChanged(curZoom, nextPan)
                                                val (cnx, cny) = clampCursorToVisibleDesktop(curCursorX, curCursorY, curZoom, nextPan, curKeyboardPanY)
                                                liveCursorX = cnx
                                                liveCursorY = cny
                                                onCursorMoved(cnx, cny)
                                            } else if (!oneFingerViewportPanActive) {
                                                // Unzoomed 1-finger swipe -> Phone-native smooth inertial scroll!
                                                oneFingerScrollActive = true
                                                if (!oneFingerScrollAnchored) {
                                                    oneFingerScrollAnchored = true
                                                    controller.nativeClient.sendMouseAbs(tapAnchorX, tapAnchorY)
                                                }
                                                val dtS = ((nowMoveMs - lastScrollTsMs).coerceIn(4L, 60L)) / 1000f
                                                lastScrollTsMs = nowMoveMs
                                                var stepX = dx
                                                var stepY = dy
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
                                                    wy = ticks * 40
                                                    scrollAccumY -= ticks * scrollStepPx
                                                }
                                                if (abs(scrollAccumX) >= scrollStepPx) {
                                                    val ticks = (scrollAccumX / scrollStepPx).toInt()
                                                    wx = -ticks * 40
                                                    scrollAccumX -= ticks * scrollStepPx
                                                }
                                                if (wx != 0 || wy != 0) {
                                                    controller.nativeClient.sendMouseWheel(wx, wy)
                                                }
                                            }
                                        }
                                    }
                                }
                                active[0].consume()
                            }
                        }

                        longPressJob?.cancel()
                        cancelThreeFingerHold()
                        longPressProgress = 0f
                        longPressScreenPos = Offset.Unspecified
                        val totalDur = eventTime - downTime
                        val cleanMultiTap = multiTouch && !gestureCancelled &&
                            !gestureContaminated &&
                            multiTouchSyncDeltaMs <= 140L &&
                            twoFingerMode == 0 &&
                            !twoFingerScrollUnlocked &&
                            abs(pinch.span - 1f) < 0.05f &&
                            twoFingerMaxNetDispPx < twoFingerTapSlopPx &&
                            totalDur <= 280L &&
                            !controller.viewOnly
                        val threeFingerLiftOutcome = threeFinger.onAllUp(eventTime, cancelled = gestureCancelled)

                        if (dragButtonHeld) {
                            setCanvasDragHeld(false, liveCursorX, liveCursorY)
                        } else if (threeFinger.holdFired) {
                            // 3-finger press-and-hold already fired right-click; suppress tap on release.
                        } else if (buttonOwnsGesture()) {
                            // A mapped or floating button already handled this contact.
                        } else if (gestureCancelled) {
                            // System gesture cancelled: emit nothing on lift
                        } else if (threeFingerLiftOutcome == ThreeFingerOutcome.QUICK_TAP && !controller.viewOnly) {
                            if (controller.inputMode == ControlInputMode.TOUCH) {
                                // 3-finger quick tap summons/toggles virtual mouse (precision pointer + floating buttons)
                                val nextVirtualMouse = !controller.precisionPointerMode
                                controller.precisionPointerMode = nextVirtualMouse
                                if (nextVirtualMouse) {
                                    controller.tabletTouchMode = false
                                    if (threeFingerCentroid != Offset.Unspecified) {
                                        val (cnx, cny) = mapTouchToDesktop(threeFingerCentroid)
                                        liveCursorX = cnx
                                        liveCursorY = cny
                                        onCursorMoved(cnx, cny)
                                        controller.nativeClient.sendMouseAbs(cnx, cny)
                                    }
                                    RemoteHaptics.click(context, controller.keyClickHaptic)
                                    controller.inlineToast = "虚拟鼠标 · 三指轻点收起"
                                } else {
                                    controller.mouseButtonsEditMode = false
                                    RemoteHaptics.tick(context, controller.keyClickHaptic)
                                    controller.inlineToast = "已收起虚拟鼠标"
                                }
                                controller.persist()
                            } else {
                                RemoteHaptics.click(context, controller.keyClickHaptic)
                                controller.nativeClient.sendMouseButtonAt(liveCursorX, liveCursorY, 3, true)
                                controller.nativeClient.sendMouseButtonAt(liveCursorX, liveCursorY, 3, false)
                            }
                        } else if (cleanMultiTap && maxTouchCount == 2) {
                            if (controller.inputMode == ControlInputMode.TOUCH) {
                                // Touch mode 2-finger tap toggles Precision Virtual Pointer mode (mutually exclusive with tablet mode)
                                val nextPrecision = !controller.precisionPointerMode
                                controller.precisionPointerMode = nextPrecision
                                if (nextPrecision) {
                                    controller.tabletTouchMode = false
                                    if (lastTwoFingerCentroid != Offset.Unspecified) {
                                        val (cnx, cny) = mapTouchToDesktop(lastTwoFingerCentroid)
                                        liveCursorX = cnx
                                        liveCursorY = cny
                                        onCursorMoved(cnx, cny)
                                        controller.nativeClient.sendMouseAbs(cnx, cny)
                                    }
                                    RemoteHaptics.click(context, controller.keyClickHaptic)
                                    controller.inlineToast = "精准光标 · 长按拖动 · 双指轻点收起"
                                } else {
                                    controller.mouseButtonsEditMode = false
                                    RemoteHaptics.tick(context, controller.keyClickHaptic)
                                    controller.inlineToast = "已收起精准虚拟箭头"
                                }
                                controller.persist()
                            } else {
                                // Mouse Pointer mode 2-finger tap -> Atomic Right Click
                                val cx = liveCursorX
                                val cy = liveCursorY
                                RemoteHaptics.click(context, controller.keyClickHaptic)
                                controller.nativeClient.sendMouseButtonAt(cx, cy, 2, true)
                                controller.nativeClient.sendMouseButtonAt(cx, cy, 2, false)
                            }
                        } else if (multiTouch && twoFingerScrollUnlocked && twoFingerMode == 2 && !controller.viewOnly &&
                            pinchZ <= 1.01f
                        ) {
                            launchWheelInertia(scrollVelX, scrollVelY)
                        } else if (!multiTouch && oneFingerScrollActive && !controller.viewOnly) {
                            launchWheelInertia(scrollVelX, scrollVelY)
                        } else if (
                            !multiTouch &&
                            !oneFingerScrollActive &&
                            !oneFingerViewportPanActive &&
                            !longPressFired &&
                            (!startedInPointerLikeMode || maxDispFromDownPx < pointerTapSlopPx) &&
                            maxDispFromDownPx <= tapSlopPx &&
                            (!startedInDirectTouch || downInsideVideo) &&
                            !controller.viewOnly
                        ) {
                            // Zero dead-zone tap: any single-finger press lifted before long-press triggers ALWAYS taps!
                            liveCursorX = tapAnchorX
                            liveCursorY = tapAnchorY
                            onCursorMoved(tapAnchorX, tapAnchorY)
                            curOnKeyboardAnchor(tapAnchorY)
                            val cx = tapAnchorX
                            val cy = tapAnchorY
                            if (startedInDirectTouch) {
                                tapRipplePos = downPos
                                tapRippleSeq++
                                RemoteHaptics.tick(context, controller.keyClickHaptic)
                                touchTapIbeamCheckSeq++
                            }
                            controller.nativeClient.sendMouseButtonAt(cx, cy, 1, true)
                            controller.nativeClient.sendMouseButtonAt(cx, cy, 1, false)
                            lastTapUpMs = eventTime
                            lastTapTarget = Offset(cx, cy)
                            lastTapUpPos = if (isPotentialDoubleTapHold) Offset.Unspecified else downPos
                            controller.consumeFullscreenWindowToggle(cx, cy)
                        }
                    } finally {
                        controller.canvasExtraTouchActive.value = false
                        fingerActiveOnStage = false
                        longPressJob?.cancel()
                        cancelThreeFingerHold()
                        longPressProgress = 0f
                        longPressScreenPos = Offset.Unspecified
                        if (dragButtonHeld) {
                            setCanvasDragHeld(false, liveCursorX, liveCursorY)
                        } else {
                            activeDragSelect = false
                            lastDragFingerScreenPos = Offset.Unspecified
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
        val latestOnFirstFrameReady by rememberUpdatedState(onFirstFrameReady)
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

            val wantHideSystemPointer = isConnected && hasFirstVideoFrame && !controller.viewOnly &&
                !controller.showDrawer && !controller.showKeyboard && !controller.showKeymapEditor &&
                !controller.annotateMode && !controller.isPipMode && !controller.authChallengeRequired &&
                (controller.externalMouseMode == ExternalMouseMode.AUTO_DESKTOP_ABSOLUTE ||
                    (controller.externalMouseMode == ExternalMouseMode.GAME_RELATIVE_LOCKED && !controller.externalMousePointerCaptured))

            val mediaStamp = controller.decoderTransport
            key(mediaStamp) { AndroidView(
                factory = { ctx ->
                    var relAccumX = 0f
                    var relAccumY = 0f
                    var capturedButtonsMask = 0
                    val capturedBtnPairs = arrayOf(
                        MotionEvent.BUTTON_PRIMARY to 1,
                        MotionEvent.BUTTON_SECONDARY to 2,
                        MotionEvent.BUTTON_TERTIARY to 3,
                        MotionEvent.BUTTON_BACK to 4,
                        MotionEvent.BUTTON_FORWARD to 5,
                    )
                    object : TextureView(ctx) {
                        override fun onPointerCaptureChange(hasCapture: Boolean) {
                            super.onPointerCaptureChange(hasCapture)
                            controller.externalMousePointerCaptured = hasCapture
                            if (!hasCapture) {
                                if (capturedButtonsMask != 0) {
                                    for ((bit, code) in capturedBtnPairs) {
                                        if ((capturedButtonsMask and bit) != 0) {
                                            controller.nativeClient.sendMouseButton(code, false)
                                        }
                                    }
                                    capturedButtonsMask = 0
                                }
                                relAccumX = 0f
                                relAccumY = 0f
                            }
                        }

                        override fun onWindowFocusChanged(hasWindowFocus: Boolean) {
                            super.onWindowFocusChanged(hasWindowFocus)
                            if (hasWindowFocus && curWantPointerCapture && !hasPointerCapture()) {
                                requestFocus()
                                requestPointerCapture()
                            }
                        }
                    }.apply {
                        captureViewRef.set(this)
                        isOpaque = true
                        isFocusable = true
                        isFocusableInTouchMode = true
                        setOnCapturedPointerListener { _, ev ->
                            if (controller.viewOnly) return@setOnCapturedPointerListener false
                            val speed = controller.pointerSpeed.coerceIn(0.4f, 2.5f)
                            when (ev.actionMasked) {
                                MotionEvent.ACTION_MOVE, MotionEvent.ACTION_HOVER_MOVE -> {
                                    val isMouseRel = (ev.source and InputDevice.SOURCE_MOUSE_RELATIVE) == InputDevice.SOURCE_MOUSE_RELATIVE
                                    var dx = 0f
                                    var dy = 0f
                                    if (isMouseRel) {
                                        for (i in 0 until ev.historySize) {
                                            dx += ev.getHistoricalX(i)
                                            dy += ev.getHistoricalY(i)
                                        }
                                        dx += ev.x
                                        dy += ev.y
                                    }
                                    if (!isMouseRel || (dx == 0f && dy == 0f)) {
                                        dx = ev.getAxisValue(MotionEvent.AXIS_RELATIVE_X)
                                        dy = ev.getAxisValue(MotionEvent.AXIS_RELATIVE_Y)
                                    }
                                    relAccumX += dx * speed * 1.2f
                                    relAccumY += dy * speed * 1.2f
                                    val ix = relAccumX.toInt()
                                    val iy = relAccumY.toInt()
                                    if (ix != 0 || iy != 0) {
                                        relAccumX -= ix
                                        relAccumY -= iy
                                        controller.nativeClient.sendMouseRel(ix, iy)
                                    }
                                    true
                                }
                                MotionEvent.ACTION_SCROLL -> {
                                    val vx = (ev.getAxisValue(MotionEvent.AXIS_HSCROLL) * 120f).roundToInt()
                                    val vy = (ev.getAxisValue(MotionEvent.AXIS_VSCROLL) * 120f).roundToInt()
                                    if (vx != 0 || vy != 0) {
                                        controller.nativeClient.sendMouseWheel(vx, vy)
                                    }
                                    true
                                }
                                MotionEvent.ACTION_BUTTON_PRESS, MotionEvent.ACTION_BUTTON_RELEASE,
                                MotionEvent.ACTION_DOWN, MotionEvent.ACTION_UP -> {
                                    val state = ev.buttonState
                                    val diff = state xor capturedButtonsMask
                                    for ((bit, code) in capturedBtnPairs) {
                                        if ((diff and bit) != 0) {
                                            val pressed = (state and bit) != 0
                                            controller.nativeClient.sendMouseButton(code, pressed)
                                            if (code == 1 && !pressed) {
                                                controller.consumeFullscreenWindowToggle(-1f, -1f)
                                            }
                                        }
                                    }
                                    capturedButtonsMask = state
                                    true
                                }
                                else -> false
                            }
                        }
                        var boundSurface: AndroidSurface? = null
                        var boundTexture: SurfaceTexture? = null
                        var boundDecoder: H264SurfaceDecoder? = null
                        var boundLease: io.qlink.viewer.DecoderCallbacks.Lease? = null

                        fun attachTexture(st: SurfaceTexture) {
                            if (boundTexture === st && boundSurface?.isValid == true && boundDecoder != null) return
                            val stamp = mediaStamp ?: return
                            val lease = controller.decoderCallbacks.attach(stamp) ?: return
                            boundLease = lease
                            val oldDec = boundDecoder
                            boundDecoder = null
                            if (oldDec != null) {
                                latestOnSurfaceDestroyed(oldDec)
                            } else {
                                runCatching { boundSurface?.release() }
                            }
                            val surface = runCatching { AndroidSurface(st) }.getOrNull()
                            if (surface == null || !surface.isValid) {
                                surface?.release()
                                boundSurface = null
                                boundTexture = null
                                controller.decoderCallbacks.detach(lease)
                                boundLease = null
                                return
                            }
                            boundTexture = st
                            boundSurface = surface
                            val dec = H264SurfaceDecoder(
                                surface = surface,
                                releaseSurfaceOnStop = true,
                                onNeedIdr = { controller.decoderCallbacks.run(lease) { controller.nativeClient.decoderIdr(stamp) } },
                                onFirstFrameReady = { source ->
                                    // A matched render callback or texture acquisition is a
                                    // readiness receipt, never an extra rendered-FPS sample.
                                    controller.decoderCallbacks.run(lease) {
                                        controller.nativeClient.decoderOutput(stamp, 6, 0L)
                                    }
                                    activityRunMain(ctx) { controller.decoderCallbacks.run(lease) { latestOnFirstFrameReady(source) } }
                                },
                                onVideoAspectChanged = { aspect ->
                                    activityRunMain(ctx) { controller.decoderCallbacks.run(lease) { latestOnDecoderAspectChanged(aspect) } }
                                },
                                onRequestCodecFallback = { fromCodec, toCodec, reason ->
                                    controller.decoderCallbacks.run(lease) { controller.nativeClient.decoderFallback(stamp, fromCodec, toCodec, reason) }
                                },
                                onDecodeSubmit = { decMs, submitMs ->
                                    controller.decoderCallbacks.run(lease) { controller.nativeClient.decoderTiming(stamp, decMs, submitMs) }
                                },
                                onOutput = { event, age -> controller.decoderCallbacks.run(lease) { controller.nativeClient.decoderOutput(stamp, event, age) } },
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
                                if (boundTexture !== st) return true
                                controller.decoderCallbacks.detach(boundLease)
                                boundLease = null
                                val oldDec = boundDecoder
                                boundDecoder = null
                                boundSurface = null
                                boundTexture = null
                                if (oldDec == null) return true
                                // Returning false transfers this exact texture to us. Keep its
                                // BufferQueue alive while the old MediaCodec drains off the UI thread.
                                oldDec.afterOwnedSurfaceRelease { runCatching { st.release() }; Unit }
                                latestOnSurfaceDestroyed(oldDec)
                                return false
                            }

                            override fun onSurfaceTextureUpdated(st: SurfaceTexture) {
                                if (boundTexture !== st) return
                                val timestamp = runCatching { st.timestamp }.getOrNull() ?: return
                                boundDecoder?.onSurfaceTextureUpdated(timestamp)
                            }
                        }

                        val existing = surfaceTexture
                        if (isAvailable && existing != null) {
                            attachTexture(existing)
                        }
                    }
                },
                update = { tv ->
                    tv.pointerIcon = if (wantHideSystemPointer) {
                        PointerIcon.getSystemIcon(tv.context, PointerIcon.TYPE_NULL)
                    } else {
                        null
                    }
                    if (wantPointerCapture) {
                        if (!tv.hasPointerCapture() && tv.hasWindowFocus()) {
                            tv.requestFocus()
                            tv.requestPointerCapture()
                        }
                    } else if (tv.hasPointerCapture()) {
                        tv.releasePointerCapture()
                    }
                    if (tv.hasPointerCapture() != controller.externalMousePointerCaptured) {
                        controller.externalMousePointerCaptured = tv.hasPointerCapture()
                    }
                },
                onRelease = { tv ->
                    if (tv.hasPointerCapture()) {
                        tv.releasePointerCapture()
                    }
                    captureViewRef.compareAndSet(tv, null)
                    controller.externalMousePointerCaptured = false
                },
                modifier = Modifier.size(width = fitW, height = fitH),
            ) }
        }

        // Redrawn DPI-aware (dp.toPx()) 13-shape virtual mouse cursor with exact hotspot alignment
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
            val cursorDp = when (shapeId) {
                11 -> 22.dp
                2 -> 21.dp
                0 -> 20.dp
                else -> 19.dp
            }
            val cursorSizePx = with(density) { cursorDp.toPx() }
            val tipPadPx = with(density) { 1.2.dp.toPx() }
            val (hotspotX, hotspotY) = when (shapeId) {
                0, 11 -> tipPadPx to tipPadPx
                2 -> (cursorSizePx * 0.34f) to (cursorSizePx * 0.08f)
                else -> (cursorSizePx * 0.5f) to (cursorSizePx * 0.5f)
            }
            val drawOffX = screenX - hotspotX
            val drawOffY = screenY - hotspotY
            val isDragVisual = activeDragSelect || controller.externalLeftButtonHeld
            val dragGlowT = if (isDragVisual) 1f else longPressProgress.coerceIn(0f, 1f)
            val dragBlue = Color(0xFF1485FF)
            val dragOutlineColor = lerp(Color(0xFF000000), dragBlue, dragGlowT)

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
                val outlineW = (0.9.dp.toPx() + 0.30.dp.toPx() * dragGlowT)
                val glowOuterW = 3.8.dp.toPx()
                val glowInnerW = 2.2.dp.toPx()
                val haloW = 2.3.dp.toPx()

                fun buildStandardArrowPath(ox: Float, oy: Float, unit: Float): Path {
                    // Strict 11.5 : 16.5 crisp Windows pointer geometry
                    return Path().apply {
                        moveTo(ox, oy)
                        lineTo(ox, oy + 15.2f * unit)
                        lineTo(ox + 3.6f * unit, oy + 11.9f * unit)
                        lineTo(ox + 6.3f * unit, oy + 16.5f * unit)
                        lineTo(ox + 8.3f * unit, oy + 15.5f * unit)
                        lineTo(ox + 5.7f * unit, oy + 11.0f * unit)
                        lineTo(ox + 11.5f * unit, oy + 11.0f * unit)
                        close()
                    }
                }

                when (shapeId) {
                    1 -> { // I-Beam
                        val top = h * 0.12f
                        val bot = h * 0.88f
                        val cap = w * 0.19f
                        if (dragGlowT > 0.01f) {
                            for ((col, sw) in listOf(
                                dragBlue.copy(alpha = 0.25f * dragGlowT) to glowOuterW,
                                dragBlue.copy(alpha = 0.52f * dragGlowT) to glowInnerW,
                            )) {
                                drawLine(col, Offset(cx - cap, top), Offset(cx + cap, top), sw, StrokeCap.Round)
                                drawLine(col, Offset(cx, top), Offset(cx, bot), sw, StrokeCap.Round)
                                drawLine(col, Offset(cx - cap, bot), Offset(cx + cap, bot), sw, StrokeCap.Round)
                            }
                        }
                        for ((col, sw) in listOf(Color(0xF0FFFFFF) to haloW, dragOutlineColor to outlineW)) {
                            drawLine(col, Offset(cx - cap, top), Offset(cx + cap, top), sw, StrokeCap.Round)
                            drawLine(col, Offset(cx, top), Offset(cx, bot), sw, StrokeCap.Round)
                            drawLine(col, Offset(cx - cap, bot), Offset(cx + cap, bot), sw, StrokeCap.Round)
                        }
                    }
                    2 -> { // Rounded anatomical pointing hand
                        val p = Path().apply {
                            // Index finger rounded tip at (0.34w, 0.08h)
                            moveTo(w * 0.27f, h * 0.45f)
                            lineTo(w * 0.27f, h * 0.14f)
                            cubicTo(w * 0.27f, h * 0.05f, w * 0.41f, h * 0.05f, w * 0.41f, h * 0.14f)
                            lineTo(w * 0.41f, h * 0.38f)
                            // Middle finger knuckle
                            cubicTo(w * 0.44f, h * 0.34f, w * 0.53f, h * 0.34f, w * 0.54f, h * 0.41f)
                            // Ring finger knuckle
                            cubicTo(w * 0.57f, h * 0.37f, w * 0.66f, h * 0.38f, w * 0.67f, h * 0.45f)
                            // Pinky knuckle
                            cubicTo(w * 0.71f, h * 0.42f, w * 0.79f, h * 0.45f, w * 0.79f, h * 0.53f)
                            // Outer palm curve down to rounded wrist base
                            cubicTo(w * 0.79f, h * 0.74f, w * 0.73f, h * 0.89f, w * 0.57f, h * 0.90f)
                            lineTo(w * 0.36f, h * 0.90f)
                            // Rounded thumb tucked on left
                            cubicTo(w * 0.26f, h * 0.90f, w * 0.21f, h * 0.78f, w * 0.14f, h * 0.64f)
                            cubicTo(w * 0.09f, h * 0.55f, w * 0.15f, h * 0.46f, w * 0.23f, h * 0.51f)
                            lineTo(w * 0.27f, h * 0.54f)
                            close()
                        }
                        if (dragGlowT > 0.01f) {
                            drawPath(p, dragBlue.copy(alpha = 0.24f * dragGlowT), style = Stroke(glowOuterW, cap = StrokeCap.Round, join = StrokeJoin.Round))
                            drawPath(p, dragBlue.copy(alpha = 0.50f * dragGlowT), style = Stroke(glowInnerW, cap = StrokeCap.Round, join = StrokeJoin.Round))
                        }
                        drawPath(p, Color.White)
                        drawPath(p, dragOutlineColor, style = Stroke(outlineW, cap = StrokeCap.Round, join = StrokeJoin.Round))
                    }
                    3 -> { // Busy / Wait spinner
                        val r = w * 0.35f
                        val sw = 1.8.dp.toPx()
                        drawCircle(Color(0x52FFFFFF), radius = r, center = Offset(cx, cy), style = Stroke(sw))
                        drawArc(
                            color = dragBlue,
                            startAngle = busySpin - 90f,
                            sweepAngle = 250f,
                            useCenter = false,
                            topLeft = Offset(cx - r, cy - r),
                            size = androidx.compose.ui.geometry.Size(r * 2f, r * 2f),
                            style = Stroke(sw, cap = StrokeCap.Round),
                        )
                    }
                    4 -> { // Fine Crosshair
                        if (dragGlowT > 0.01f) {
                            drawLine(dragBlue.copy(alpha = 0.34f * dragGlowT), Offset(cx, h * 0.10f), Offset(cx, h * 0.90f), glowInnerW, StrokeCap.Round)
                            drawLine(dragBlue.copy(alpha = 0.34f * dragGlowT), Offset(w * 0.10f, cy), Offset(w * 0.90f, cy), glowInnerW, StrokeCap.Round)
                        }
                        for ((col, sw) in listOf(Color(0xF0FFFFFF) to haloW, dragOutlineColor to outlineW)) {
                            drawLine(col, Offset(cx, h * 0.10f), Offset(cx, h * 0.90f), sw, StrokeCap.Round)
                            drawLine(col, Offset(w * 0.10f, cy), Offset(w * 0.90f, cy), sw, StrokeCap.Round)
                        }
                    }
                    5, 6, 7, 8, 9 -> { // Resize (V, H, NW-SE, NE-SW) & 4-Way Move with full double-ended arrowheads
                        val layers = buildList {
                            if (dragGlowT > 0.01f) {
                                add(dragBlue.copy(alpha = 0.34f * dragGlowT) to glowOuterW)
                            }
                            add(Color(0xF2FFFFFF) to haloW)
                            add(dragOutlineColor to outlineW)
                        }
                        val head = w * 0.16f
                        for ((col, sw) in layers) {
                            if (shapeId == 5 || shapeId == 9) {
                                // Vertical shaft + top & bottom arrowheads
                                drawLine(col, Offset(cx, h * 0.14f), Offset(cx, h * 0.86f), sw, StrokeCap.Round)
                                drawLine(col, Offset(cx - head, h * 0.14f + head), Offset(cx, h * 0.14f), sw, StrokeCap.Round)
                                drawLine(col, Offset(cx + head, h * 0.14f + head), Offset(cx, h * 0.14f), sw, StrokeCap.Round)
                                drawLine(col, Offset(cx - head, h * 0.86f - head), Offset(cx, h * 0.86f), sw, StrokeCap.Round)
                                drawLine(col, Offset(cx + head, h * 0.86f - head), Offset(cx, h * 0.86f), sw, StrokeCap.Round)
                            }
                            if (shapeId == 6 || shapeId == 9) {
                                // Horizontal shaft + left & right arrowheads
                                drawLine(col, Offset(w * 0.14f, cy), Offset(w * 0.86f, cy), sw, StrokeCap.Round)
                                drawLine(col, Offset(w * 0.14f + head, cy - head), Offset(w * 0.14f, cy), sw, StrokeCap.Round)
                                drawLine(col, Offset(w * 0.14f + head, cy + head), Offset(w * 0.14f, cy), sw, StrokeCap.Round)
                                drawLine(col, Offset(w * 0.86f - head, cy - head), Offset(w * 0.86f, cy), sw, StrokeCap.Round)
                                drawLine(col, Offset(w * 0.86f - head, cy + head), Offset(w * 0.86f, cy), sw, StrokeCap.Round)
                            }
                            if (shapeId == 7) {
                                // NW-SE diagonal shaft + BOTH top-left and bottom-right arrowheads
                                val a = w * 0.17f
                                val b = w * 0.83f
                                val wing = w * 0.21f
                                drawLine(col, Offset(a, a), Offset(b, b), sw, StrokeCap.Round)
                                // Top-left arrowhead
                                drawLine(col, Offset(a + wing, a), Offset(a, a), sw, StrokeCap.Round)
                                drawLine(col, Offset(a, a + wing), Offset(a, a), sw, StrokeCap.Round)
                                // Bottom-right arrowhead
                                drawLine(col, Offset(b - wing, b), Offset(b, b), sw, StrokeCap.Round)
                                drawLine(col, Offset(b, b - wing), Offset(b, b), sw, StrokeCap.Round)
                            }
                            if (shapeId == 8) {
                                // NE-SW diagonal shaft + BOTH top-right and bottom-left arrowheads
                                val a = w * 0.17f
                                val b = w * 0.83f
                                val wing = w * 0.21f
                                drawLine(col, Offset(b, a), Offset(a, b), sw, StrokeCap.Round)
                                // Top-right arrowhead
                                drawLine(col, Offset(b - wing, a), Offset(b, a), sw, StrokeCap.Round)
                                drawLine(col, Offset(b, a + wing), Offset(b, a), sw, StrokeCap.Round)
                                // Bottom-left arrowhead
                                drawLine(col, Offset(a + wing, b), Offset(a, b), sw, StrokeCap.Round)
                                drawLine(col, Offset(a, b - wing), Offset(a, b), sw, StrokeCap.Round)
                            }
                        }
                    }
                    10 -> { // Forbidden / No
                        val r = w * 0.35f
                        val sw = 1.6.dp.toPx()
                        drawCircle(Color(0xF5FFFFFF), radius = r, center = Offset(cx, cy))
                        drawCircle(Color(0xFFEA3323), radius = r, center = Offset(cx, cy), style = Stroke(sw))
                        drawLine(
                            Color(0xFFEA3323),
                            Offset(cx - r * 0.65f, cy - r * 0.65f),
                            Offset(cx + r * 0.65f, cy + r * 0.65f),
                            sw,
                            StrokeCap.Round,
                        )
                    }
                    11 -> { // AppStarting: 11.5:16.5 crisp arrow + animated mini blue spinner
                        val unit = min(w * 0.62f / 11.5f, (h - tipPadPx * 2f) / 16.5f)
                        val p = buildStandardArrowPath(tipPadPx, tipPadPx, unit)
                        if (dragGlowT > 0.01f) {
                            drawPath(p, dragBlue.copy(alpha = 0.24f * dragGlowT), style = Stroke(glowOuterW, cap = StrokeCap.Round, join = StrokeJoin.Round))
                            drawPath(p, dragBlue.copy(alpha = 0.50f * dragGlowT), style = Stroke(glowInnerW, cap = StrokeCap.Round, join = StrokeJoin.Round))
                        }
                        drawPath(p, Color.White)
                        drawPath(p, dragOutlineColor, style = Stroke(outlineW, cap = StrokeCap.Round, join = StrokeJoin.Round))
                        val r = w * 0.18f
                        val sc = Offset(w * 0.74f, h * 0.28f)
                        val sw = 1.4.dp.toPx()
                        drawCircle(Color(0x48FFFFFF), radius = r, center = sc, style = Stroke(sw))
                        drawArc(
                            color = dragBlue,
                            startAngle = busySpin - 90f,
                            sweepAngle = 240f,
                            useCenter = false,
                            topLeft = Offset(sc.x - r, sc.y - r),
                            size = androidx.compose.ui.geometry.Size(r * 2f, r * 2f),
                            style = Stroke(sw, cap = StrokeCap.Round),
                        )
                    }
                    12 -> { // Middle-Click Auto-Scroll Compass
                        val r = w * 0.44f
                        drawCircle(Color(0xE0FFFFFF), radius = r, center = Offset(cx, cy))
                        drawCircle(Color(0xC8000000), radius = r, center = Offset(cx, cy), style = Stroke(0.9.dp.toPx()))
                        drawCircle(Color(0xE0000000), radius = w * 0.09f, center = Offset(cx, cy))
                        val d = r * 0.66f
                        val a = w * 0.105f
                        drawPath(Path().apply { moveTo(cx, cy - d - a); lineTo(cx - a, cy - d + a * 0.4f); lineTo(cx + a, cy - d + a * 0.4f); close() }, Color(0xE0000000))
                        drawPath(Path().apply { moveTo(cx, cy + d + a); lineTo(cx - a, cy + d - a * 0.4f); lineTo(cx + a, cy + d - a * 0.4f); close() }, Color(0xE0000000))
                        drawPath(Path().apply { moveTo(cx - d - a, cy); lineTo(cx - d + a * 0.4f, cy - a); lineTo(cx - d + a * 0.4f, cy + a); close() }, Color(0xE0000000))
                        drawPath(Path().apply { moveTo(cx + d + a, cy); lineTo(cx + d - a * 0.4f, cy - a); lineTo(cx + d - a * 0.4f, cy + a); close() }, Color(0xE0000000))
                    }
                    else -> { // Default Arrow (shapeId == 0): exact 11.5:16.5 polygon, white fill + 0.9dp black outline, #1485FF drag glow
                        val unit = min((w - tipPadPx * 2f) / 11.5f, (h - tipPadPx * 2f) / 16.5f)
                        val p = buildStandardArrowPath(tipPadPx, tipPadPx, unit)
                        if (dragGlowT > 0.01f) {
                            drawPath(
                                p,
                                color = dragBlue.copy(alpha = 0.25f * dragGlowT),
                                style = Stroke(width = glowOuterW, cap = StrokeCap.Round, join = StrokeJoin.Round),
                            )
                            drawPath(
                                p,
                                color = dragBlue.copy(alpha = 0.52f * dragGlowT),
                                style = Stroke(width = glowInnerW, cap = StrokeCap.Round, join = StrokeJoin.Round),
                            )
                        }
                        drawPath(p, Color.White)
                        drawPath(
                            p,
                            color = dragOutlineColor,
                            style = Stroke(width = outlineW, cap = StrokeCap.Round, join = StrokeJoin.Round),
                        )
                    }
                }
            }
        }

        // Standalone Touch Feedback Canvas (renders EVEN WHEN virtualMouseInTouch == false!):
        // 1. Soft translucent white tap ripple
        // 2. Circular radial progress halo right above finger during 380ms long-press drag
        // 3. Blue ring when drag starts
        if (!controller.isPipMode && isConnected && hasFirstVideoFrame && !controller.viewOnly) {
            val rippleP = tapRippleAnim.value
            val confirmP = dragConfirmAnim.value
            val showFeedbackCanvas =
                (tapRipplePos != Offset.Unspecified && rippleP < 0.99f) ||
                    (longPressProgress > 0.01f && longPressScreenPos != Offset.Unspecified) ||
                    (dragConfirmPos != Offset.Unspecified && confirmP < 0.99f)
            if (showFeedbackCanvas) {
                Canvas(modifier = Modifier.fillMaxSize()) {
                    if (tapRipplePos != Offset.Unspecified && rippleP < 0.99f) {
                        val r = (6.dp.toPx() + 20.dp.toPx() * rippleP)
                        val a = (1f - rippleP).coerceIn(0f, 1f)
                        drawCircle(
                            color = Color.White.copy(alpha = 0.20f * a),
                            radius = r,
                            center = tapRipplePos,
                        )
                        drawCircle(
                            color = Color.White.copy(alpha = 0.58f * a),
                            radius = r,
                            center = tapRipplePos,
                            style = Stroke(width = 1.6.dp.toPx()),
                        )
                    }
                    if (longPressProgress > 0.01f && longPressScreenPos != Offset.Unspecified) {
                        val radius = 18.dp.toPx()
                        val pad = 28.dp.toPx()
                        val hx = longPressScreenPos.x.coerceIn(pad, (size.width - pad).coerceAtLeast(pad))
                        val hy = (longPressScreenPos.y - 44.dp.toPx()).coerceIn(pad, (size.height - pad).coerceAtLeast(pad))
                        val center = Offset(hx, hy)
                        drawCircle(color = Color(0x8A141822), radius = radius + 2.dp.toPx(), center = center)
                        drawCircle(
                            color = Color(0x45FFFFFF),
                            radius = radius,
                            center = center,
                            style = Stroke(width = 2.8.dp.toPx()),
                        )
                        drawArc(
                            color = Color(0xFF1485FF),
                            startAngle = -90f,
                            sweepAngle = 360f * longPressProgress.coerceIn(0f, 1f),
                            useCenter = false,
                            topLeft = Offset(hx - radius, hy - radius),
                            size = androidx.compose.ui.geometry.Size(radius * 2f, radius * 2f),
                            style = Stroke(width = 3.dp.toPx(), cap = StrokeCap.Round),
                        )
                    }
                    if (dragConfirmPos != Offset.Unspecified && confirmP < 0.99f) {
                        val pad = 28.dp.toPx()
                        val hx = dragConfirmPos.x.coerceIn(pad, (size.width - pad).coerceAtLeast(pad))
                        val hy = (dragConfirmPos.y - 44.dp.toPx()).coerceIn(pad, (size.height - pad).coerceAtLeast(pad))
                        val center = Offset(hx, hy)
                        val r = 18.dp.toPx() + 14.dp.toPx() * confirmP
                        val a = (1f - confirmP).coerceIn(0f, 1f)
                        drawCircle(
                            color = Color(0xFF1485FF).copy(alpha = 0.25f * a),
                            radius = r,
                            center = center,
                        )
                        drawCircle(
                            color = Color(0xFF1485FF).copy(alpha = 0.88f * a),
                            radius = r,
                            center = center,
                            style = Stroke(width = 2.6.dp.toPx()),
                        )
                    }
                }
            }
        }

        // Top-center Drag Indicator Pill while double-tap-hold dragging in Phone Direct Touch
        if (!controller.isPipMode && isConnected && hasFirstVideoFrame && activeDragSelect &&
            controller.inputMode == ControlInputMode.TOUCH && !controller.precisionPointerMode
        ) {
            Surface(
                shape = CircleShape,
                color = Color(0xCC141822),
                border = BorderStroke(1.dp, Color(0xB81485FF)),
                modifier = Modifier
                    .align(Alignment.TopCenter)
                    .windowInsetsPadding(WindowInsets.statusBars.union(WindowInsets.displayCutout))
                    .padding(top = 10.dp),
            ) {
                Row(
                    modifier = Modifier.padding(horizontal = 11.dp, vertical = 4.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(5.dp),
                ) {
                    Box(Modifier.size(6.dp).clip(CircleShape).background(Color(0xFF1485FF)))
                    Text(
                        text = "拖拽中",
                        color = Color.White,
                        fontSize = 11.sp,
                        fontWeight = FontWeight.SemiBold,
                        maxLines = 1,
                        softWrap = false,
                    )
                }
            }
        }

        // Smart Text-Field Input Pill when cursor becomes I-Beam (shapeId == 1) after a touch tap
        AnimatedVisibility(
            visible = showSmartInputPill && !controller.hostUpdateActive && !controller.showGuideOverlay && !controller.isPipMode && isConnected && hasFirstVideoFrame &&
                !controller.showKeyboard && !imeVisible && !controller.viewOnly,
            enter = fadeIn(tween(150)) + slideInVertically(initialOffsetY = { it / 2 }),
            exit = fadeOut(tween(150)) + slideOutVertically(targetOffsetY = { it / 2 }),
            modifier = Modifier
                .align(Alignment.BottomCenter)
                .padding(bottom = 14.dp),
        ) {
            Surface(
                onClick = {
                    showSmartInputPill = false
                    onOpenKeyboard()
                },
                shape = CircleShape,
                color = Color(0xDC161B26),
                border = BorderStroke(0.9.dp, RemoteColors.PrimaryBlue.copy(alpha = 0.78f)),
                shadowElevation = 6.dp,
            ) {
                Row(
                    modifier = Modifier.padding(horizontal = 13.dp, vertical = 6.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    QlinkRemoteKeyboardIcon(tint = RemoteColors.PrimaryBlue, size = 14.dp)
                    Text(
                        text = "输入文字",
                        color = Color.White,
                        fontSize = 12.sp,
                        fontWeight = FontWeight.SemiBold,
                        maxLines = 1,
                        softWrap = false,
                    )
                }
            }
        }

        // Top-left Compact Expandable Network HUD (hidden in PiP, guide, host update, before first frame, & during layout edit modes)
        // Independent statusBars + displayCutout avoidance keeps HUD clear of punch-hole/status bar even when
        // adaptiveNotchAvoidance is OFF for full-bleed video (zero double padding when adaptiveNotchAvoidance is ON).
        if (!controller.isPipMode &&
            !controller.hostUpdateActive &&
            !controller.showGuideOverlay &&
            isConnected &&
            hasFirstVideoFrame &&
            !controller.showKeymapEditor &&
            !controller.mouseButtonsEditMode
        ) {
            Box(
                modifier = Modifier
                    .align(Alignment.TopStart)
                    .windowInsetsPadding(WindowInsets.statusBars.union(WindowInsets.displayCutout)),
            ) {
                if (controller.showDesktopNetworkHud) {
                    RemoteNetworkHudOverlay(controller = controller, isConnected = isConnected)
                } else {
                    RemoteSignalBars(
                        controller,
                        modifier = Modifier.padding(start = 8.dp, top = 6.dp)
                            .background(Color.Black.copy(alpha = 0.5f), CircleShape)
                            .padding(horizontal = 8.dp, vertical = 6.dp),
                    )
                }
            }
        }

        // Non-Obstructive Ultra-Compact Zoom Reset Pill tucked in top-end safe corner (auto-dims after 2s idle)
        if (!controller.isPipMode && !controller.hostUpdateActive && !controller.showGuideOverlay && isConnected && hasFirstVideoFrame && zoomScale > 1.01f) {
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
                    .windowInsetsPadding(WindowInsets.statusBars.union(WindowInsets.displayCutout))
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
        // Never flash connecting overlay during exit dissolve! (`BlackHostUpdateOverlay` renders topmost in root Box.)
        if (!controller.isExiting && !controller.hostUpdateActive && isDormantSuspended) {
            Box(
                modifier = Modifier
                    .fillMaxSize()
                    .background(Color(0xB8090B10)),
                contentAlignment = Alignment.Center,
            ) {
                Surface(
                    shape = RoundedCornerShape(22.dp),
                    color = Color(0xD9161820),
                    border = BorderStroke(0.8.dp, Color(0x2EFFFFFF)),
                    shadowElevation = 14.dp,
                    modifier = Modifier
                        .padding(horizontal = 28.dp)
                        .widthIn(max = 320.dp),
                ) {
                    Column(
                        modifier = Modifier.padding(horizontal = 22.dp, vertical = 20.dp),
                        horizontalAlignment = Alignment.CenterHorizontally,
                        verticalArrangement = Arrangement.spacedBy(10.dp),
                    ) {
                        Text(
                            text = "已进入省电休眠",
                            color = Color.White,
                            fontSize = 16.sp,
                            fontWeight = FontWeight.SemiBold,
                        )
                        Text(
                            text = "后台保活已自动释放，零耗电等待中，随时可恢复连接「$targetName」",
                            color = Color(0xB8FFFFFF),
                            fontSize = 12.5.sp,
                            textAlign = TextAlign.Center,
                            lineHeight = 18.sp,
                        )
                        Spacer(Modifier.height(4.dp))
                        Row(
                            horizontalArrangement = Arrangement.spacedBy(10.dp),
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            Surface(
                                onClick = onExit,
                                shape = CircleShape,
                                color = Color(0x1FFFFFFF),
                                border = BorderStroke(0.6.dp, Color(0x28FFFFFF)),
                            ) {
                                Text(
                                    text = "退出远控",
                                    color = Color(0xCCFFFFFF),
                                    fontSize = 13.sp,
                                    fontWeight = FontWeight.Medium,
                                    modifier = Modifier.padding(horizontal = 16.dp, vertical = 9.dp),
                                )
                            }
                            Surface(
                                onClick = onResumeFromDormant,
                                shape = CircleShape,
                                color = RemoteColors.PrimaryBlue,
                            ) {
                                Text(
                                    text = "恢复连接",
                                    color = Color.White,
                                    fontSize = 13.sp,
                                    fontWeight = FontWeight.SemiBold,
                                    modifier = Modifier.padding(horizontal = 18.dp, vertical = 9.dp),
                                )
                            }
                        }
                    }
                }
            }
        } else if (!controller.isExiting && !controller.hostUpdateActive && isAutoResuming && firstFrameStallReason == null && (!isConnected || !hasFirstVideoFrame)) {
            Box(
                modifier = Modifier
                    .fillMaxSize()
                    .background(Color(0x66090B10)),
                contentAlignment = Alignment.Center,
            ) {
                Surface(
                    shape = CircleShape,
                    color = Color(0xD9161820),
                    border = BorderStroke(0.8.dp, Color(0x33FFFFFF)),
                    shadowElevation = 12.dp,
                ) {
                    Row(
                        modifier = Modifier.padding(horizontal = 18.dp, vertical = 11.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(10.dp),
                    ) {
                        CircularProgressIndicator(
                            color = Color.White,
                            strokeWidth = 2.dp,
                            modifier = Modifier.size(15.dp),
                        )
                        Text(
                            text = "正在恢复连接...",
                            color = Color.White,
                            fontSize = 13.5.sp,
                            fontWeight = FontWeight.SemiBold,
                        )
                    }
                }
            }
        } else if (!controller.isExiting && !controller.hostUpdateActive && (!isConnected || !hasFirstVideoFrame)) {
            val stallReason = firstFrameStallReason?.takeIf {
                isConnected && !hasFirstVideoFrame && !controller.authChallengeRequired
            }
            val isDisconnectedOrFailed = !isConnected && controller.connectionFailed
            BlackConnectingOverlay(
                statusText = when {
                    controller.authChallengeRequired -> "等待输入协助验证码"
                    stallReason != null -> stallReason
                    isConnected -> "同步桌面画面..."
                    else -> statusText.trim().ifBlank { "连接信令服务..." }
                },
                showReconnect = isDisconnectedOrFailed || stallReason != null,
                awaitingSurfaceFrame = isConnected && !controller.authChallengeRequired,
                onReconnect = onReconnect,
                onUnlock = if (isConnected && !controller.authChallengeRequired &&
                    (controller.captureBlockedReason.trim() == "winlogon_requires_service" || controller.hostSessionLocked)
                ) onManualUnlock else null,
                onExit = onExit,
            )
        }
    }
}

internal fun localizeCaptureBlockedReason(raw: String): String? {
    val blocked = raw.trim()
    if (blocked.isEmpty()) return null
    return when {
        blocked == "winlogon_requires_service" ->
            "被控电脑处于锁屏界面，需启动系统服务或解锁后重试"
        blocked.startsWith("capture_start_failed:capture_open:") -> "被控端画面采集无法启动"
        blocked.startsWith("capture_start_failed:encoder_open:") -> "被控端视频编码器无法启动"
        blocked.startsWith("first_frame_timeout:no_encoder:") ->
            "被控端视频编码器不可用，请检查显卡驱动或重启被控端后重试"
        blocked.startsWith("first_frame_timeout:") ->
            "被控端桌面画面采集超时，请检查显示器状态后重试"
        blocked.contains(':') && blocked.all { it.code < 128 } ->
            "被控端桌面画面准备异常，请重试"
        else -> blocked
    }
}

internal sealed class FirstFrameStallDecision {
    data object SilentRelayFallback : FirstFrameStallDecision()
    data class ShowStallReason(val reason: String) : FirstFrameStallDecision()
}

internal fun resolveFirstFrameStallDecision(
    autoFallbackAlreadyTried: Boolean,
    isOnRelayPath: Boolean,
    noVideoRx: Boolean,
    allowRelay: Boolean,
    captureBlockedReason: String,
): FirstFrameStallDecision {
    val localizedBlocked = localizeCaptureBlockedReason(captureBlockedReason)
    if (!autoFallbackAlreadyTried && !isOnRelayPath && noVideoRx && localizedBlocked == null && allowRelay) {
        return FirstFrameStallDecision.SilentRelayFallback
    }
    val reason = when {
        localizedBlocked != null -> localizedBlocked
        noVideoRx -> "未收到远程画面数据，请检查网络后重试"
        else -> "被控端桌面画面准备超时，请重试"
    }
    return FirstFrameStallDecision.ShowStallReason(reason)
}

private fun activityRunMain(ctx: Context, block: () -> Unit) {
    android.os.Handler(android.os.Looper.getMainLooper()).post(block)
}
