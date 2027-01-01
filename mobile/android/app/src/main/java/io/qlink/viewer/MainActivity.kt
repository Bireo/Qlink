package io.qlink.viewer

import android.Manifest
import android.app.ActivityManager
import android.app.KeyguardManager
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.content.pm.ActivityInfo
import android.content.res.Configuration
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.Color as AndroidColor
import android.net.ConnectivityManager
import android.net.LinkProperties
import android.net.Network
import android.net.NetworkCapabilities
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.VibrationEffect
import android.os.Vibrator
import io.qlink.viewer.remote.*
import android.util.Base64
import android.util.LruCache
import android.view.InputDevice
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.WindowManager
import android.widget.EditText
import androidx.activity.ComponentActivity
import androidx.activity.SystemBarStyle
import androidx.activity.compose.BackHandler
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.ContentTransform
import androidx.compose.animation.EnterTransition
import androidx.compose.animation.ExitTransition
import androidx.compose.animation.animateColorAsState
import androidx.compose.animation.core.FastOutSlowInEasing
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
import androidx.compose.animation.expandVertically
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.scaleIn
import androidx.compose.animation.scaleOut
import androidx.compose.animation.shrinkVertically
import androidx.compose.animation.slideInHorizontally
import androidx.compose.animation.slideInVertically
import androidx.compose.animation.slideOutHorizontally
import androidx.compose.animation.slideOutVertically
import androidx.compose.animation.togetherWith
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.gestures.detectDragGestures
import androidx.compose.foundation.gestures.detectHorizontalDragGestures
import androidx.compose.foundation.gestures.detectVerticalDragGestures
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.interaction.collectIsPressedAsState
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ArrowBack
import androidx.compose.material.icons.automirrored.rounded.KeyboardArrowRight
import androidx.compose.material.icons.rounded.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.rotate
import androidx.compose.ui.draw.scale
import androidx.compose.ui.draw.shadow
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.rememberGraphicsLayer
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.drawscope.rotate
import androidx.compose.ui.graphics.drawscope.scale
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.input.pointer.util.VelocityTracker
import androidx.compose.ui.zIndex
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalClipboardManager
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.input.VisualTransformation
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import androidx.biometric.BiometricManager
import androidx.biometric.BiometricPrompt
import androidx.core.content.ContextCompat
import androidx.core.graphics.drawable.toBitmap
import androidx.fragment.app.FragmentActivity
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import androidx.lifecycle.lifecycleScope
import com.google.zxing.BarcodeFormat
import com.google.zxing.EncodeHintType
import com.google.zxing.qrcode.QRCodeWriter
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.HttpURLConnection
import java.net.Inet4Address
import java.net.InetAddress
import java.net.NetworkInterface
import java.net.URL
import kotlin.math.hypot
import kotlin.math.roundToInt

private val BgCanvas = Color(0xFFF5F5F7)
private val CardWhite = Color(0xFFFFFFFF)
private val BrandBlue = Color(0xFF007AFF)
private val BrandBlueSoft = Color(0xFFE8F2FF)
private val OnlineGreen = Color(0xFF30D158)
private val TextPrimary = Color(0xFF1D1D1F)
private val TextSecondary = Color(0xFF6E6E73)
private val DividerGray = Color(0xFFEAECEF)

// A native reconnect can deliver its first IDR before the UI has retired
// the previous TextureView. Route frames by transport on the callback thread.
private class DesktopMediaIngress {
    private var generation = 0L
    private var active: DecoderTransport? = null
    private var decoder: H264SurfaceDecoder? = null
    private val early = EarlyIdrBuffer()
    private var missedDelta = false

    @Synchronized fun begin(next: Long) {
        if (next < generation) return
        generation = next
        active = null
        decoder = null
        early.begin(next)
    }

    @Synchronized fun connected(stamp: DecoderTransport) {
        if (generation != stamp.generation || active == stamp) return
        active = stamp
        decoder = null
        early.begin(generation)
        missedDelta = false
    }

    @Synchronized fun close(owner: Long) {
        if (owner == generation && active != null) begin(generation)
    }

    @Synchronized fun current(owner: Long) = active?.generation == owner

    @Synchronized fun attach(stamp: DecoderTransport, surface: H264SurfaceDecoder): Boolean {
        if (active != stamp) return false
        surface.bindInputGeneration(generation)
        decoder = surface
        early.consumeForSurface(generation)?.let {
            surface.decodeFrame(generation, it.data, it.keyframe, it.rtpTs90k, it.codec)
            if (missedDelta) surface.requireNextKeyframe()
        }
        return true
    }

    @Synchronized fun detach(surface: H264SurfaceDecoder) {
        if (decoder === surface) decoder = null
    }

    @Synchronized fun submit(owner: Long, codec: Int, keyframe: Boolean, pts: Int, bytes: ByteArray): Boolean {
        if (active?.generation != owner) return false
        val surface = decoder
        if (surface != null) {
            surface.decodeFrame(owner, bytes, keyframe, pts, codec)
        } else {
            missedDelta = !early.bufferIfSurfaceAbsent(owner, codec, keyframe, pts, bytes, generation)
        }
        return true
    }
}

private data class TelemetryState(
    val routeName: String = "连接中",
    val fps: Float = 0f,
    val kbps: Float = 0f,
    val rttMs: Float = 0f,
    val fecRecovered: Int = 0,
    val elapsedSec: Int = 0,
)

private data class RemoteSessionSnapshot(
    val targetId: String,
    val targetName: String,
    val viewOnly: Boolean,
    val isLandscape: Boolean,
    val inputMode: ControlInputMode,
    val soundEnabled: Boolean,
    val relayAssist: Boolean,
    val isAssistSession: Boolean,
    val suspendedAtMs: Long,
)

private data class LastActiveSession(
    val deviceId: String,
    val deviceName: String,
    val timestampMs: Long,
)

private const val PREF_LAST_ACTIVE_DEVICE_ID = "qlink.last_active_session.device_id"
private const val PREF_LAST_ACTIVE_DEVICE_NAME = "qlink.last_active_session.device_name"
private const val PREF_LAST_ACTIVE_TIMESTAMP_MS = "qlink.last_active_session.timestamp_ms"
private const val LAST_ACTIVE_SESSION_MAX_AGE_MS = 15L * 60L * 1000L

private fun saveLastActiveSession(
    prefs: android.content.SharedPreferences,
    deviceId: String,
    deviceName: String,
) {
    val id = deviceId.trim()
    if (id.isEmpty()) return
    prefs.edit()
        .putString(PREF_LAST_ACTIVE_DEVICE_ID, id)
        .putString(PREF_LAST_ACTIVE_DEVICE_NAME, deviceName.trim().ifEmpty { id })
        .putLong(PREF_LAST_ACTIVE_TIMESTAMP_MS, System.currentTimeMillis())
        .apply()
}

private fun clearLastActiveSession(prefs: android.content.SharedPreferences) {
    prefs.edit()
        .remove(PREF_LAST_ACTIVE_DEVICE_ID)
        .remove(PREF_LAST_ACTIVE_DEVICE_NAME)
        .remove(PREF_LAST_ACTIVE_TIMESTAMP_MS)
        .apply()
}

private fun loadValidLastActiveSession(prefs: android.content.SharedPreferences): LastActiveSession? {
    val id = prefs.getString(PREF_LAST_ACTIVE_DEVICE_ID, "").orEmpty().trim()
    val name = prefs.getString(PREF_LAST_ACTIVE_DEVICE_NAME, "").orEmpty().trim()
    val ts = prefs.getLong(PREF_LAST_ACTIVE_TIMESTAMP_MS, 0L)
    if (id.isEmpty() || ts <= 0L) return null
    val age = System.currentTimeMillis() - ts
    if (age < 0L || age > LAST_ACTIVE_SESSION_MAX_AGE_MS) {
        clearLastActiveSession(prefs)
        return null
    }
    return LastActiveSession(
        deviceId = id,
        deviceName = name.ifEmpty { id },
        timestampMs = ts,
    )
}

private val mobileFileAgentControlScope = kotlinx.coroutines.CoroutineScope(
    kotlinx.coroutines.SupervisorJob() + Dispatchers.IO,
)
private val mobileFileAgentControlQueue = kotlinx.coroutines.channels.Channel<() -> Unit>(
    kotlinx.coroutines.channels.Channel.UNLIMITED,
).also { queue ->
    mobileFileAgentControlScope.launch {
        for (op in queue) {
            runCatching { op() }
        }
    }
}

private fun enqueueMobileFileAgentOp(op: () -> Unit) {
    mobileFileAgentControlQueue.trySend(op)
}

private fun isCellularNetworkActive(context: Context): Boolean {
    return runCatching {
        val cm = context.getSystemService(Context.CONNECTIVITY_SERVICE) as? ConnectivityManager
        val caps = cm?.getNetworkCapabilities(cm.activeNetwork)
        caps?.hasTransport(NetworkCapabilities.TRANSPORT_CELLULAR) == true
    }.getOrDefault(false)
}

private fun parseWolMacBytes(raw: String): ByteArray? {
    val clean = raw.trim().replace(":", "").replace("-", "").replace(".", "").replace(" ", "")
    if (clean.length != 12) return null
    val out = ByteArray(6)
    for (i in 0 until 6) {
        val byteVal = clean.substring(i * 2, i * 2 + 2).toIntOrNull(16) ?: return null
        out[i] = byteVal.toByte()
    }
    if (out.all { it == 0.toByte() } || out.all { it == 0xFF.toByte() }) return null
    return out
}

private fun formatWolMac(bytes: ByteArray): String =
    bytes.joinToString(":") { "%02X".format(it.toInt() and 0xFF) }

private suspend fun fetchDeviceMacAddressFromHub(
    hubHttp: String,
    token: String,
    deviceId: String,
): String? = withContext(Dispatchers.IO) {
    if (hubHttp.isBlank() || token.isBlank() || deviceId.isBlank()) return@withContext null
    runCatching {
        val base = hubHttp.trimEnd('/')
        val conn = (URL("$base/api/devices").openConnection() as HttpURLConnection).apply {
            requestMethod = "GET"
            connectTimeout = 5000
            readTimeout = 5000
            setRequestProperty("Authorization", "Bearer $token")
            setRequestProperty("Accept", "application/json")
        }
        try {
            if (conn.responseCode !in 200..299) return@runCatching null
            val body = conn.inputStream.bufferedReader().use { it.readText() }
            val arr = JSONObject(body).optJSONArray("devices") ?: return@runCatching null
            for (i in 0 until arr.length()) {
                val obj = arr.optJSONObject(i) ?: continue
                if (obj.optString("device_id") == deviceId) {
                    val topMac = obj.optString("mac_address", "").trim()
                    if (topMac.isNotEmpty()) return@runCatching topMac
                    val hwMac = obj.optJSONObject("hardware")?.optString("mac_address", "").orEmpty().trim()
                    if (hwMac.isNotEmpty()) return@runCatching hwMac
                }
            }
            null
        } finally {
            conn.disconnect()
        }
    }.getOrNull()
}

/**
 * Constructs a standard 102-byte IEEE 802.3 Wake-on-LAN Magic Packet (6x 0xFF + 16x MAC)
 * and broadcasts it over UDP port 9 to all active LAN interface directed subnet broadcasts
 * as well as 255.255.255.255.
 */
private suspend fun sendWolMagicPacket(context: Context, macBytes: ByteArray): Result<Int> = withContext(Dispatchers.IO) {
    runCatching {
        require(macBytes.size == 6) { "MAC 地址长度无效" }
        val packet = ByteArray(102)
        for (i in 0 until 6) packet[i] = 0xFF.toByte()
        for (rep in 0 until 16) {
            System.arraycopy(macBytes, 0, packet, 6 + rep * 6, 6)
        }

        val targets = LinkedHashSet<InetAddress>()
        runCatching {
            val ifaces = NetworkInterface.getNetworkInterfaces()
            while (ifaces != null && ifaces.hasMoreElements()) {
                val iface = ifaces.nextElement()
                if (!iface.isUp || iface.isLoopback) continue
                for (ia in iface.interfaceAddresses) {
                    val bcast = ia.broadcast ?: continue
                    if (bcast is Inet4Address) {
                        targets.add(bcast)
                    }
                }
            }
        }
        targets.add(InetAddress.getByName("255.255.255.255"))

        var sentCount = 0
        var lastErr: Throwable? = null
        LanMulticastLock(context).use {
            DatagramSocket().use { socket ->
                socket.broadcast = true
                for (addr in targets) {
                    runCatching {
                        socket.send(DatagramPacket(packet, packet.size, addr, 9))
                        sentCount++
                    }.onFailure { lastErr = it }
                }
            }
        }
        if (sentCount == 0) {
            throw (lastErr ?: IllegalStateException("未找到可用的局域网广播接口"))
        }
        sentCount
    }
}

private fun collectLocalAndroidHardware(context: Context): DeviceHardware {
    val cpu = runCatching {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            Build.SOC_MODEL?.takeIf { it.isNotBlank() && !it.equals("unknown", ignoreCase = true) }
        } else {
            null
        } ?: Build.HARDWARE.orEmpty()
    }.getOrDefault(Build.HARDWARE.orEmpty())

    val brand = Build.BRAND.orEmpty().trim()
    val model = Build.MODEL.orEmpty().trim()
    val gpuModel = when {
        brand.isEmpty() -> model
        model.startsWith(brand, ignoreCase = true) -> model
        else -> "$brand $model".trim()
    }

    val ramGb = runCatching {
        val am = context.getSystemService(Context.ACTIVITY_SERVICE) as? ActivityManager
        val mi = ActivityManager.MemoryInfo()
        am?.getMemoryInfo(mi)
        if (mi.totalMem > 0L) {
            (mi.totalMem.toDouble() / (1024.0 * 1024.0 * 1024.0)).roundToInt().coerceAtLeast(1)
        } else {
            0
        }
    }.getOrDefault(0)

    val screen = runCatching {
        val wm = context.getSystemService(Context.WINDOW_SERVICE) as? WindowManager
        var realW = 0
        var realH = 0
        var refreshHz = 60
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            val b = wm?.maximumWindowMetrics?.bounds
            if (b != null) {
                realW = b.width()
                realH = b.height()
            }
            @Suppress("DEPRECATION")
            val disp = runCatching { context.display }.getOrNull() ?: wm?.defaultDisplay
            refreshHz = disp?.refreshRate?.roundToInt()?.coerceAtLeast(30) ?: 60
        } else {
            val dm = android.util.DisplayMetrics()
            @Suppress("DEPRECATION")
            val disp = wm?.defaultDisplay
            @Suppress("DEPRECATION")
            disp?.getRealMetrics(dm)
            realW = dm.widthPixels
            realH = dm.heightPixels
            refreshHz = disp?.refreshRate?.roundToInt()?.coerceAtLeast(30) ?: 60
        }
        if (realW <= 0 || realH <= 0) {
            val dm = context.resources.displayMetrics
            realW = dm.widthPixels
            realH = dm.heightPixels
        }
        if (realW > 0 && realH > 0) "${realW}x${realH} @ ${refreshHz}Hz" else ""
    }.getOrDefault("")

    val lanIp = runCatching {
        var fallbackIp = ""
        val ifaces = NetworkInterface.getNetworkInterfaces()
        while (ifaces != null && ifaces.hasMoreElements()) {
            val nif = ifaces.nextElement()
            if (!nif.isUp || nif.isLoopback) continue
            val addrs = nif.inetAddresses
            while (addrs.hasMoreElements()) {
                val addr = addrs.nextElement()
                if (addr is Inet4Address && !addr.isLoopbackAddress) {
                    val ip = addr.hostAddress.orEmpty()
                    if (ip.startsWith("192.168.") || ip.startsWith("10.") || ip.startsWith("172.")) {
                        return@runCatching ip
                    }
                    if (fallbackIp.isEmpty()) fallbackIp = ip
                }
            }
        }
        fallbackIp
    }.getOrDefault("")

    return DeviceHardware(
        cpu = cpu,
        gpu = gpuModel,
        ramGb = ramGb,
        osVersion = "Android ${Build.VERSION.RELEASE}",
        screen = screen,
        lanIp = lanIp,
    )
}

private fun DeviceHardware.toJson(): JSONObject = JSONObject().apply {
    if (cpu.isNotBlank()) put("cpu", cpu)
    if (gpu.isNotBlank()) put("gpu", gpu)
    if (ramGb > 0) put("ram_gb", ramGb)
    if (osVersion.isNotBlank()) put("os_version", osVersion)
    if (screen.isNotBlank()) put("screen", screen)
    if (lanIp.isNotBlank()) put("lan_ip", lanIp)
}

/**
 * Invokes the Android phone's native system unlock authentication (fingerprint, face unlock,
 * PIN, pattern, or password — automatically adapting to whatever the user configured in Android
 * System Settings, with automatic fallback from biometric to system PIN/pattern/password).
 * If the phone has no lock screen configured at all, proceeds gracefully without blocking.
 */
fun authenticateSystemUnlock(
    activity: FragmentActivity,
    title: String,
    subtitle: String,
    onAuthenticated: () -> Unit,
    onCancelledOrFailed: (String) -> Unit,
) {
    if (activity.isFinishing || activity.isDestroyed) {
        onCancelledOrFailed("页面不可用")
        return
    }
    val keyguardManager = activity.getSystemService(Context.KEYGUARD_SERVICE) as? KeyguardManager
    val deviceSecure = keyguardManager?.isDeviceSecure == true
    val biometricManager = BiometricManager.from(activity)

    fun buildCallback() = object : BiometricPrompt.AuthenticationCallback() {
        override fun onAuthenticationSucceeded(result: BiometricPrompt.AuthenticationResult) {
            onAuthenticated()
        }

        override fun onAuthenticationError(errorCode: Int, errString: CharSequence) {
            val msg = when (errorCode) {
                BiometricPrompt.ERROR_USER_CANCELED,
                BiometricPrompt.ERROR_NEGATIVE_BUTTON,
                BiometricPrompt.ERROR_CANCELED -> "已取消验证"
                else -> errString.toString().ifBlank { "身份验证失败" }
            }
            onCancelledOrFailed(msg)
        }
    }

    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
        val unified = BiometricManager.Authenticators.BIOMETRIC_STRONG or
            BiometricManager.Authenticators.BIOMETRIC_WEAK or
            BiometricManager.Authenticators.DEVICE_CREDENTIAL
        val canUnified = biometricManager.canAuthenticate(unified)
        val effectiveAuthenticators = when {
            canUnified == BiometricManager.BIOMETRIC_SUCCESS -> unified
            deviceSecure && biometricManager.canAuthenticate(BiometricManager.Authenticators.DEVICE_CREDENTIAL) == BiometricManager.BIOMETRIC_SUCCESS ->
                BiometricManager.Authenticators.DEVICE_CREDENTIAL
            else -> {
                // Phone has no lock screen / credential enrolled — do not block the user
                onAuthenticated()
                return
            }
        }
        val prompt = BiometricPrompt(activity, ContextCompat.getMainExecutor(activity), buildCallback())
        val promptInfo = BiometricPrompt.PromptInfo.Builder()
            .setTitle(title)
            .setSubtitle(subtitle)
            .setAllowedAuthenticators(effectiveAuthenticators)
            .build()
        runCatching {
            prompt.authenticate(promptInfo)
        }.onFailure { err ->
            onCancelledOrFailed(err.message ?: "无法调起系统验证")
        }
        return
    }

    // API 26–29: use setDeviceCredentialAllowed(true) when phone lock screen is configured
    if (!deviceSecure) {
        onAuthenticated()
        return
    }
    val prompt = BiometricPrompt(activity, ContextCompat.getMainExecutor(activity), buildCallback())
    @Suppress("DEPRECATION")
    val promptInfo = BiometricPrompt.PromptInfo.Builder()
        .setTitle(title)
        .setSubtitle(subtitle)
        .setDeviceCredentialAllowed(true)
        .build()
    runCatching {
        prompt.authenticate(promptInfo)
    }.onFailure { err ->
        onCancelledOrFailed(err.message ?: "无法调起系统验证")
    }
}

class MainActivity : FragmentActivity() {
    private lateinit var nativeClient: QlinkNative
    private var thermalObservation: AutoCloseable? = null
    internal lateinit var lanMulticastLock: LanMulticastLock
    private val audioPlayer = java.util.concurrent.atomic.AtomicReference<LowLatencyAudioPlayer?>(null)
    @Volatile
    internal var remoteInputPassthroughActive: Boolean = false
    @Volatile
    internal var remoteLocalInputBlocked: Boolean = false
    @Volatile
    internal var remoteExternalKeyboardEnabled: Boolean = true
    @Volatile
    internal var remoteImeTabActive: Boolean = false
    @Volatile
    internal var activeRemoteController: RemoteSessionController? = null
    @Volatile
    internal var hasLiveRemoteSession: Boolean = false
    @Volatile
    internal var activeRemoteTargetIdForLifecycle: String? = null
    @Volatile
    internal var activeRemoteNameForLifecycle: String = ""
    @Volatile
    internal var remoteBackgroundPausedByPipDismiss: Boolean = false
    internal var isInPipModeState by mutableStateOf(false)
    internal var isBootstrapReady by mutableStateOf(false)
    private var gamepadButtonsMask: Int = 0
    private var gamepadHatMask: Int = 0
    private var gpLt: Int = 0
    private var gpRt: Int = 0
    private var gpLx: Int = 0
    private var gpLy: Int = 0
    private var gpRx: Int = 0
    private var gpRy: Int = 0

    internal fun resetGamepadState() {
        gamepadButtonsMask = 0
        gamepadHatMask = 0
        gpLt = 0
        gpRt = 0
        gpLx = 0
        gpLy = 0
        gpRx = 0
        gpRy = 0
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
    }

    override fun onPictureInPictureModeChanged(
        isInPictureInPictureMode: Boolean,
        newConfig: Configuration,
    ) {
        super.onPictureInPictureModeChanged(isInPictureInPictureMode, newConfig)
        isInPipModeState = isInPictureInPictureMode
        QlinkKeepAliveService.setPipActive(this, isInPictureInPictureMode)
        val controller = activeRemoteController
        if (controller != null) {
            controller.isPipMode = isInPictureInPictureMode
        }
        if (!isInPictureInPictureMode &&
            !isChangingConfigurations &&
            controller != null &&
            hasLiveRemoteSession &&
            !controller.isExiting &&
            !controller.isAssistSession
        ) {
            val targetId = activeRemoteTargetIdForLifecycle
            if (!targetId.isNullOrBlank()) {
                val prefs = getSharedPreferences(QlinkKeepAliveService.PREFS_NAME, Context.MODE_PRIVATE)
                saveLastActiveSession(prefs, targetId, activeRemoteNameForLifecycle.ifBlank { targetId })
            }
        }
        // When user dismisses PiP while app is stopped in background, Compose LaunchedEffect is paused;
        // pause remote video and start background grace countdown directly from this native Activity callback.
        if (!isInPictureInPictureMode &&
            !lifecycle.currentState.isAtLeast(Lifecycle.State.STARTED) &&
            !isChangingConfigurations
        ) {
            if (controller != null && hasLiveRemoteSession && !controller.isExiting) {
                remoteBackgroundPausedByPipDismiss = true
                controller.nativeClient.setVideoPaused(true)
                QlinkKeepAliveService.enterBackgroundGrace(
                    context = this,
                    graceSec = QlinkKeepAliveService.readBgGraceSec(this),
                )
            }
        }
    }

    override fun dispatchKeyEvent(event: KeyEvent): Boolean {
        if (remoteInputPassthroughActive && event.keyCode != KeyEvent.KEYCODE_BACK && event.keyCode != KeyEvent.KEYCODE_VOLUME_UP && event.keyCode != KeyEvent.KEYCODE_VOLUME_DOWN) {
            // Prevent hijacking hardware keyboard / key events when a local dialog, overlay,
            // AppleTextField, or local non-remote EditText currently holds input focus.
            // Only route/trap keys into SentinelImeEditText when Tab 0 (System IME) is active;
            // when Tab 1 (Quick Combos) or Tab 2 (Full Virtual Keyboard) is open, let external
            // hardware keyboards flow cleanly to remote input.
            val focused = currentFocus
            val focusedLocalText = focused is EditText &&
                (focused.tag != SENTINEL_IME_TAG || remoteImeTabActive)
            if (focusedLocalText || remoteLocalInputBlocked || !hasWindowFocus() || LocalTextInputFocusGuard.isFocused()) {
                return super.dispatchKeyEvent(event)
            }

            val src = event.source
            val isGamepad = (src and InputDevice.SOURCE_GAMEPAD) == InputDevice.SOURCE_GAMEPAD ||
                (src and InputDevice.SOURCE_JOYSTICK) == InputDevice.SOURCE_JOYSTICK
            if (isGamepad) {
                val bit = when (event.keyCode) {
                    KeyEvent.KEYCODE_DPAD_UP -> 0x0001
                    KeyEvent.KEYCODE_DPAD_DOWN -> 0x0002
                    KeyEvent.KEYCODE_DPAD_LEFT -> 0x0004
                    KeyEvent.KEYCODE_DPAD_RIGHT -> 0x0008
                    KeyEvent.KEYCODE_BUTTON_START -> 0x0010
                    KeyEvent.KEYCODE_BUTTON_SELECT -> 0x0020
                    KeyEvent.KEYCODE_BUTTON_THUMBL -> 0x0040
                    KeyEvent.KEYCODE_BUTTON_THUMBR -> 0x0080
                    KeyEvent.KEYCODE_BUTTON_L1 -> 0x0100
                    KeyEvent.KEYCODE_BUTTON_R1 -> 0x0200
                    KeyEvent.KEYCODE_BUTTON_A -> 0x1000
                    KeyEvent.KEYCODE_BUTTON_B -> 0x2000
                    KeyEvent.KEYCODE_BUTTON_X -> 0x4000
                    KeyEvent.KEYCODE_BUTTON_Y -> 0x8000
                    else -> 0
                }
                if (bit != 0) {
                    gamepadButtonsMask = if (event.action == KeyEvent.ACTION_DOWN) (gamepadButtonsMask or bit) else (gamepadButtonsMask and bit.inv())
                    nativeClient.sendGamepad(
                        0,
                        gamepadButtonsMask or gamepadHatMask,
                        gpLt,
                        gpRt,
                        gpLx,
                        gpLy,
                        gpRx,
                        gpRy,
                    )
                    return true
                }
            } else if (event.device?.isVirtual == false) {
                val vk = androidKeyCodeToWinVk(event.keyCode)
                if (vk != 0) {
                    if (event.action == KeyEvent.ACTION_DOWN && remoteExternalKeyboardEnabled) {
                        nativeClient.sendKey(vk, 0, true)
                        return true
                    } else if (event.action == KeyEvent.ACTION_UP) {
                        nativeClient.sendKey(vk, 0, false)
                        if (remoteExternalKeyboardEnabled) return true
                    }
                }
            }
        }
        return super.dispatchKeyEvent(event)
    }

    override fun dispatchGenericMotionEvent(event: MotionEvent): Boolean {
        if (remoteInputPassthroughActive && !remoteLocalInputBlocked && hasWindowFocus() && event.action == MotionEvent.ACTION_MOVE) {
            val src = event.source
            if ((src and InputDevice.SOURCE_JOYSTICK) == InputDevice.SOURCE_JOYSTICK) {
                val lx = (event.getAxisValue(MotionEvent.AXIS_X) * 32767f).toInt().coerceIn(-32768, 32767)
                val ly = (-event.getAxisValue(MotionEvent.AXIS_Y) * 32767f).toInt().coerceIn(-32768, 32767)
                val rx = (event.getAxisValue(MotionEvent.AXIS_Z) * 32767f).toInt().coerceIn(-32768, 32767)
                val ry = (-event.getAxisValue(MotionEvent.AXIS_RZ) * 32767f).toInt().coerceIn(-32768, 32767)
                val lt = (maxOf(event.getAxisValue(MotionEvent.AXIS_LTRIGGER), event.getAxisValue(MotionEvent.AXIS_BRAKE)) * 255f).toInt().coerceIn(0, 255)
                val rt = (maxOf(event.getAxisValue(MotionEvent.AXIS_RTRIGGER), event.getAxisValue(MotionEvent.AXIS_GAS)) * 255f).toInt().coerceIn(0, 255)
                val hatX = event.getAxisValue(MotionEvent.AXIS_HAT_X)
                val hatY = event.getAxisValue(MotionEvent.AXIS_HAT_Y)
                var hatMask = 0
                if (hatY <= -0.5f) hatMask = hatMask or 0x0001
                if (hatY >= 0.5f) hatMask = hatMask or 0x0002
                if (hatX <= -0.5f) hatMask = hatMask or 0x0004
                if (hatX >= 0.5f) hatMask = hatMask or 0x0008
                gpLt = lt
                gpRt = rt
                gpLx = lx
                gpLy = ly
                gpRx = rx
                gpRy = ry
                gamepadHatMask = hatMask
                nativeClient.sendGamepad(
                    0,
                    gamepadButtonsMask or gamepadHatMask,
                    gpLt,
                    gpRt,
                    gpLx,
                    gpLy,
                    gpRx,
                    gpRy,
                )
                return true
            }
        }
        return super.dispatchGenericMotionEvent(event)
    }

    private fun androidKeyCodeToWinVk(kc: Int): Int = when (kc) {
        in KeyEvent.KEYCODE_A..KeyEvent.KEYCODE_Z -> 0x41 + (kc - KeyEvent.KEYCODE_A)
        in KeyEvent.KEYCODE_0..KeyEvent.KEYCODE_9 -> 0x30 + (kc - KeyEvent.KEYCODE_0)
        in KeyEvent.KEYCODE_F1..KeyEvent.KEYCODE_F12 -> 0x70 + (kc - KeyEvent.KEYCODE_F1)
        KeyEvent.KEYCODE_ENTER, KeyEvent.KEYCODE_NUMPAD_ENTER -> 0x0D
        KeyEvent.KEYCODE_ESCAPE -> 0x1B
        KeyEvent.KEYCODE_DEL -> 0x08
        KeyEvent.KEYCODE_FORWARD_DEL -> 0x2E
        KeyEvent.KEYCODE_TAB -> 0x09
        KeyEvent.KEYCODE_SPACE -> 0x20
        KeyEvent.KEYCODE_DPAD_LEFT -> 0x25
        KeyEvent.KEYCODE_DPAD_UP -> 0x26
        KeyEvent.KEYCODE_DPAD_RIGHT -> 0x27
        KeyEvent.KEYCODE_DPAD_DOWN -> 0x28
        KeyEvent.KEYCODE_SHIFT_LEFT, KeyEvent.KEYCODE_SHIFT_RIGHT -> 0x10
        KeyEvent.KEYCODE_CTRL_LEFT, KeyEvent.KEYCODE_CTRL_RIGHT -> 0x11
        KeyEvent.KEYCODE_ALT_LEFT, KeyEvent.KEYCODE_ALT_RIGHT -> 0x12
        KeyEvent.KEYCODE_META_LEFT, KeyEvent.KEYCODE_META_RIGHT -> 0x5B
        else -> 0
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        setTheme(R.style.Theme_Qlink_App)
        super.onCreate(savedInstanceState)
        enableEdgeToEdge(
            statusBarStyle = SystemBarStyle.light(AndroidColor.TRANSPARENT, AndroidColor.TRANSPARENT),
            navigationBarStyle = SystemBarStyle.light(AndroidColor.TRANSPARENT, AndroidColor.TRANSPARENT)
        )
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        // Unlock highest native display refresh rate (90/120/144Hz) for smooth Compose UI & remote stream
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.M) {
            runCatching {
                val activeDisplay = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) display else @Suppress("DEPRECATION") windowManager.defaultDisplay
                val bestMode = activeDisplay?.supportedModes
                    ?.filter { it.physicalWidth == activeDisplay.mode.physicalWidth && it.physicalHeight == activeDisplay.mode.physicalHeight }
                    ?.maxByOrNull { it.refreshRate }
                if (bestMode != null && bestMode.refreshRate > 60.5f) {
                    val lp = window.attributes
                    lp.preferredDisplayModeId = bestMode.modeId
                    lp.preferredRefreshRate = bestMode.refreshRate
                    window.attributes = lp
                }
            }
        }

        val idFile = File(filesDir, "qlink-android-identity.json")
        nativeClient = QlinkNative(idFile.absolutePath)
        thermalObservation = CodecCapabilityProbe.observeThermalLevel(this, nativeClient::reportThermalState)
        lanMulticastLock = LanMulticastLock(this)
        // Offload MediaCodecList hardware probing and telemetry setup off the UI thread
        // so Compose first-frame composition starts immediately with zero main-thread jank.
        lifecycleScope.launch(Dispatchers.Default) {
            runCatching { DevTelemetry.init(this@MainActivity) }
            val probedCaps = runCatching { CodecCapabilityProbe.probe(this@MainActivity) }.getOrNull()
            if (probedCaps != null) {
                nativeClient.setVideoCaps(
                    probedCaps.codecMask,
                    probedCaps.maxWidth,
                    probedCaps.maxHeight,
                    probedCaps.maxFps,
                )
            }
            withContext(Dispatchers.Main) {
                isBootstrapReady = true
            }
        }

        setContent {
            val softTypography = Typography(
                headlineLarge = TextStyle(fontFamily = FontFamily.SansSerif, fontWeight = FontWeight.Bold, fontSize = 26.sp, letterSpacing = 0.1.sp),
                titleLarge = TextStyle(fontFamily = FontFamily.SansSerif, fontWeight = FontWeight.Bold, fontSize = 20.sp, letterSpacing = 0.1.sp),
                titleMedium = TextStyle(fontFamily = FontFamily.SansSerif, fontWeight = FontWeight.SemiBold, fontSize = 16.sp, letterSpacing = 0.15.sp),
                bodyLarge = TextStyle(fontFamily = FontFamily.SansSerif, fontWeight = FontWeight.Medium, fontSize = 15.sp, letterSpacing = 0.15.sp),
                bodyMedium = TextStyle(fontFamily = FontFamily.SansSerif, fontWeight = FontWeight.Medium, fontSize = 14.sp, letterSpacing = 0.15.sp),
                labelMedium = TextStyle(fontFamily = FontFamily.SansSerif, fontWeight = FontWeight.Medium, fontSize = 12.sp, letterSpacing = 0.2.sp),
            )
            MaterialTheme(
                colorScheme = lightColorScheme(
                    primary = BrandBlue,
                    background = BgCanvas,
                    surface = CardWhite,
                    onBackground = TextPrimary,
                    onSurface = TextPrimary,
                ),
                typography = softTypography,
            ) {
                QlinkAndroidRoot(
                    activity = this,
                    nativeClient = nativeClient,
                    audioPlayer = audioPlayer,
                )
            }
        }
    }

    override fun onDestroy() {
        // Revoke original capture before asynchronous native retirement.
        activeRemoteController?.micActive = false
        thermalObservation?.close()
        thermalObservation = null
        super.onDestroy()
        if (::lanMulticastLock.isInitialized) {
            lanMulticastLock.release()
        }
        QlinkKeepAliveService.stopAll(this)
        audioPlayer.getAndSet(null)?.release()
        nativeClient.destroy()
    }
}

@Composable
private fun QlinkAndroidRoot(
    activity: ComponentActivity,
    nativeClient: QlinkNative,
    audioPlayer: java.util.concurrent.atomic.AtomicReference<LowLatencyAudioPlayer?>,
) {
    val ctx = LocalContext.current
    val prefs = remember { ctx.getSharedPreferences("qlink_v2_prefs", Context.MODE_PRIVATE) }
    val permissionController = remember(activity) { AndroidPermissionController(activity) }
    val lanMulticastLock = remember(activity) {
        (activity as? MainActivity)?.lanMulticastLock ?: LanMulticastLock(activity)
    }
    val lanLockEpoch = remember { java.util.concurrent.atomic.AtomicLong(0L) }
    var lanDiscoveryReleaseJob by remember { mutableStateOf<Job?>(null) }
    val scope = rememberCoroutineScope()

    fun beginLanDiscoveryMulticastLock() {
        lanLockEpoch.incrementAndGet()
        lanDiscoveryReleaseJob?.cancel()
        lanDiscoveryReleaseJob = null
        lanMulticastLock.acquire()
    }

    fun releaseLanDiscoveryMulticastLock(delayMs: Long = 0L) {
        val epoch = lanLockEpoch.incrementAndGet()
        lanDiscoveryReleaseJob?.cancel()
        if (delayMs <= 0L) {
            lanDiscoveryReleaseJob = null
            lanMulticastLock.release()
        } else {
            lanDiscoveryReleaseJob = scope.launch {
                try {
                    delay(delayMs)
                } finally {
                    if (lanLockEpoch.get() == epoch) {
                        lanMulticastLock.release()
                    }
                }
            }
        }
    }

    var hubHttp by remember {
        val saved = prefs.getString("hub_http", HubAccountClient.DEFAULT_HUB_HTTP).orEmpty().trim()
        val isLegacy = saved.isBlank() ||
            saved.contains("workers.dev", ignoreCase = true) ||
            saved.contains("typeflow.l.cd/api/qlink", ignoreCase = true) ||
            saved.contains("hub.qlinkapp.top:8443", ignoreCase = true)
        val resolved = if (isLegacy) HubAccountClient.DEFAULT_HUB_HTTP else saved
        if (isLegacy && saved != resolved) {
            prefs.edit().putString("hub_http", resolved).apply()
        }
        mutableStateOf(resolved)
    }
    var authToken by remember { mutableStateOf(prefs.getString("auth_token", "") ?: "") }
    var currentUser by remember {
        val uname = prefs.getString("user_name", "") ?: ""
        val dname = prefs.getString("display_name", "") ?: ""
        mutableStateOf(
            if (uname.isNotEmpty()) {
                AccountUser(
                    id = prefs.getString("user_id", "") ?: "",
                    username = uname,
                    displayName = dname.ifBlank { uname },
                    email = prefs.getString("user_email", "") ?: "",
                    emailVerified = prefs.getBoolean("user_email_verified", false),
                    bio = prefs.getString("user_bio", "") ?: "",
                    avatar = prefs.getString("user_avatar", "") ?: "",
                    totpEnabled = prefs.getBoolean("user_totp_enabled", false),
                    hasPassword = prefs.getBoolean("user_has_password", true),
                    recoveryCodesRemaining = prefs.getInt("user_recovery_codes_remaining", 0),
                )
            } else null
        )
    }

    var devices by remember { mutableStateOf<List<AccountDevice>>(emptyList()) }
    var hasLoadedOnce by remember { mutableStateOf(false) }
    var refreshing by remember { mutableStateOf(false) }
    var toastMsg by remember { mutableStateOf<String?>(null) }

    // Navigation state
    var activeTab by remember { mutableIntStateOf(0) } // 0=设备 1=协助 2=文件 3=我的
    var profileSubPage by remember { mutableStateOf<String?>(null) }
    var selectedDevice by remember { mutableStateOf<AccountDevice?>(null) }
    var showQrScanner by remember { mutableStateOf(false) }
    var pendingQrAuth by remember { mutableStateOf<QrScanInfo?>(null) }

    // Remote desktop session state
    var activeRemoteTargetId by remember { mutableStateOf<String?>(null) }
    var activeRemoteName by remember { mutableStateOf("") }
    var activeViewOnly by remember { mutableStateOf(false) }
    var bgGraceSec by remember { mutableIntStateOf(QlinkKeepAliveService.readBgGraceSec(ctx)) }
    var dormantSessionSnapshot by remember { mutableStateOf<RemoteSessionSnapshot?>(null) }
    var isAutoResumingFromDormant by remember { mutableStateOf(false) }
    var coldStartResumeSession by remember { mutableStateOf<LastActiveSession?>(loadValidLastActiveSession(prefs)) }
    var forceRelay by remember { mutableStateOf(prefs.getBoolean("force_relay", false)) }
    var allowPureRelay by remember { mutableStateOf(false) }
    var allowCfRelay by remember { mutableStateOf(false) }
    // Per-session ONLY relay speed optimization (always defaults to false = Direct/P2P, auto-resets on exit!)
    var sessionRelayBoost by remember { mutableStateOf(false) }
    val remoteUiPrefs = remember { activity.getSharedPreferences("qlink_remote_ui_v2", Context.MODE_PRIVATE) }
    var keepScreenOn by remember { mutableStateOf(prefs.getBoolean("keep_screen_on", true)) }
    var defaultMuted by remember { mutableStateOf(prefs.getBoolean("default_muted", false)) }
    var showHud by remember { mutableStateOf(remoteUiPrefs.getBoolean("show_hud", prefs.getBoolean("show_hud", true))) }
    var showMouseButtons by remember { mutableStateOf(remoteUiPrefs.getBoolean("show_mouse_buttons", prefs.getBoolean("show_vmouse", true))) }
    var autoCheckUpdate by remember { mutableStateOf(prefs.getBoolean("auto_check_update", true)) }
    var pendingUpdateManifest by remember { mutableStateOf<UpdateManifest?>(null) }
    var checkingUpdate by remember { mutableStateOf(false) }
    var dismissedUpdateVersion by remember { mutableStateOf("") }
    var pendingTakeoverDevice by remember { mutableStateOf<AccountDevice?>(null) }
    val currentAppVersion = remember { AppUpdater.currentAppVersion(ctx) }
    var isConnected by remember { mutableStateOf(false) }
    var hasFirstVideoFrame by remember { mutableStateOf(false) }
    var sessionStatus by remember { mutableStateOf("正在连接...") }
    var telemetry by remember { mutableStateOf(TelemetryState()) }
    var audioMuted by remember { mutableStateOf(prefs.getBoolean("default_muted", false)) }
    val audioMutedRef = remember { java.util.concurrent.atomic.AtomicBoolean(prefs.getBoolean("default_muted", false)) }
    var surfaceDecoder by remember { mutableStateOf<H264SurfaceDecoder?>(null) }
    val surfaceDecoderRef = remember { java.util.concurrent.atomic.AtomicReference<H264SurfaceDecoder?>(null) }
    val leaseOps = remember { OrderedControlLeases() }
    val remoteSessionGenRef = remember { java.util.concurrent.atomic.AtomicLong(0L) }
    val mediaIngress = remember(nativeClient) { DesktopMediaIngress() }

    // Modular remote workspace controller (single source of truth for v2 UI + host commands)
    val remoteController = remember(nativeClient) {
        RemoteSessionController(activity, nativeClient).also { ctl ->
            ctl.bindToolAccount(currentUser?.id)
            ctl.localTextureFps = { surfaceDecoderRef.get()?.latchedFps() }
            ctl.localLatchedSize = { surfaceDecoderRef.get()?.latchedOutputSize() }
        }
    }
    fun retireDecoderSurface() {
        remoteController.clearAssistPrompt()
        remoteController.bindDecoderTransport(null)
        remoteController.telemetry = remoteController.telemetry.copy(routeCode = null, renderedFps = null)
        surfaceDecoderRef.getAndSet(null)?.let { decoder ->
            mediaIngress.detach(decoder)
            decoder.retire()
        }
        surfaceDecoder = null
    }

    LaunchedEffect(keepScreenOn) {
        if (keepScreenOn) {
            activity.window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        } else {
            activity.window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        }
    }

    LaunchedEffect(authToken, hubHttp) {
        if (authToken.isNotBlank()) {
            runCatching { HubAccountClient.me(hubHttp, authToken) }
                .onSuccess { fresh ->
                    currentUser = fresh
                    prefs.edit()
                        .putString("display_name", fresh.displayName)
                        .putString("user_email", fresh.email)
                        .putBoolean("user_email_verified", fresh.emailVerified)
                        .putString("user_bio", fresh.bio)
                        .putString("user_avatar", fresh.avatar)
                        .putBoolean("user_totp_enabled", fresh.totpEnabled)
                        .putBoolean("user_has_password", fresh.hasPassword)
                        .putInt("user_recovery_codes_remaining", fresh.recoveryCodesRemaining)
                        .apply()
                }
                .onFailure { err ->
                    val isUnauthorized = (err as? HubHttpException)?.statusCode == 401 ||
                        (err.message?.contains("令牌无效") == true) ||
                        (err.message?.contains("已过期") == true)
                    if (isUnauthorized) {
                        authToken = ""
                        currentUser = null
                        devices = emptyList()
                        prefs.edit()
                            .remove("auth_token")
                            .remove("user_id")
                            .remove("user_name")
                            .remove("display_name")
                            .remove("user_email")
                            .remove("user_email_verified")
                            .remove("user_bio")
                            .remove("user_avatar")
                            .remove("user_totp_enabled")
                            .remove("user_has_password")
                            .remove("user_recovery_codes_remaining")
                            .apply()
                        toastMsg = "登录状态已过期，请重新登录"
                    }
                }
        }
    }

    val localDeviceId = remember { nativeClient.deviceId().ifBlank { "QL-ANDROID-LOCAL" } }
    val deviceModelName = remember {
        val m = Build.MODEL?.trim().orEmpty()
        val b = Build.BRAND?.trim().orEmpty()
        if (m.lowercase().startsWith(b.lowercase())) m else "$b $m".trim().ifBlank { "Android 设备" }
    }

    fun showToast(msg: String) {
        toastMsg = msg
        DevTelemetry.logUi("toast", msg.take(120))
    }

    LaunchedEffect(toastMsg) {
        if (toastMsg != null) {
            delay(2000)
            toastMsg = null
        }
    }

    fun registerAccountListener() {
        val accountTicket = remoteController.toolAccount.capture()
        if (accountTicket == 0L) return
        nativeClient.setEventListener(object : QlinkListener {
            override fun onState(stateCode: Int, route: String, detail: String) {}
            override fun onVideoFrame(codec: Int, keyframe: Boolean, frameId: Int, rtpTs90k: Int, data: ByteArray) {}
            override fun onAudioPcm(sampleRate: Int, channels: Int, pcm: ShortArray) {}
            override fun onTelemetry(rttMs: Float, fps: Float, kbps: Float, fecRecovered: Int, routeCode: Int) {}
            override fun onEventJson(eventJson: String) {
                if (!remoteController.toolAccount.current(accountTicket)) return
                activity.runOnUiThread {
                    if (!remoteController.toolAccount.current(accountTicket)) return@runOnUiThread
                    remoteController.ingestEventJson(
                        raw = eventJson,
                        onRemoteClipboard = { txt ->
                            val cm = activity.getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager
                            cm?.setPrimaryClip(ClipData.newPlainText("Qlink", txt))
                        },
                        onRumble = { large, small ->
                            val amp = ((maxOf(large, small)).coerceIn(20, 255))
                            val vib = activity.getSystemService(Context.VIBRATOR_SERVICE) as? Vibrator
                            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                                vib?.vibrate(VibrationEffect.createOneShot(45L, amp))
                            } else {
                                @Suppress("DEPRECATION")
                                vib?.vibrate(45L)
                            }
                        },
                    )
                }
            }
        })
    }
    fun persistSession(token: String, user: AccountUser) {
        if (currentUser?.id != user.id) {
            remoteController.micActive = false
            remoteController.toolAccount.pause()
            remoteController.clearAccountTools()
            nativeClient.clearEventListener()
            nativeClient.disconnect()
            remoteController.bindToolAccount(user.id)
            remoteController.toolAccount.resume()
            registerAccountListener()
        }
        authToken = token
        currentUser = user
        prefs.edit()
            .putString("hub_http", hubHttp)
            .putString("auth_token", token)
            .putString("user_id", user.id)
            .putString("user_name", user.username)
            .putString("display_name", user.displayName)
            .putString("user_email", user.email)
            .putBoolean("user_email_verified", user.emailVerified)
            .putString("user_bio", user.bio)
            .putString("user_avatar", user.avatar)
            .putBoolean("user_totp_enabled", user.totpEnabled)
            .putBoolean("user_has_password", user.hasPassword)
            .putInt("user_recovery_codes_remaining", user.recoveryCodesRemaining)
            .apply()
    }

    var boundSessionKey by remember { mutableStateOf("") }
    val recentlyRemovedIds = remember { mutableMapOf<String, Long>() }

    fun logout() {
        remoteController.micActive = false
        remoteController.toolAccount.pause()
        remoteController.clearAccountTools()
        nativeClient.clearEventListener()
        retireDecoderSurface()
        enqueueMobileFileAgentOp { MobileFileAgent.stop() }
        val prevToken = authToken
        val prevHub = hubHttp
        val prevId = localDeviceId
        if (prevToken.isNotBlank() && prevId.startsWith("QL-")) {
            scope.launch(Dispatchers.IO) {
                runCatching { HubAccountClient.heartbeatDevice(prevHub, prevToken, prevId, online = false) }
            }
        }
        leaseOps.nextIntent()
        mediaIngress.begin(remoteSessionGenRef.incrementAndGet())
        nativeClient.disconnect()
        activeRemoteTargetId = null
        dormantSessionSnapshot = null
        isAutoResumingFromDormant = false
        coldStartResumeSession = null
        clearLastActiveSession(prefs)
        selectedDevice = null
        pendingQrAuth = null
        showQrScanner = false
        authToken = ""
        currentUser = null
        remoteController.bindToolAccount(null)
        remoteController.toolAccount.resume()
        registerAccountListener()
        devices = emptyList()
        hasLoadedOnce = false
        boundSessionKey = ""
        recentlyRemovedIds.clear()
        prefs.edit()
            .remove("auth_token")
            .remove("user_id")
            .remove("user_name")
            .remove("display_name")
            .remove("user_email")
            .remove("user_email_verified")
            .remove("user_bio")
            .remove("user_avatar")
            .remove("user_totp_enabled")
            .remove("user_has_password")
            .remove("user_recovery_codes_remaining")
            .apply()
    }

    suspend fun ensureDeviceBound(): Boolean {
        val accountId = currentUser?.id?.takeIf { it.isNotBlank() } ?: prefs.getString("user_id", "") ?: ""
        if (authToken.isBlank() || !localDeviceId.startsWith("QL-") || accountId.isBlank()) return false
        val bindKey = "$authToken|$localDeviceId|$accountId"
        if (boundSessionKey == bindKey) return true
        val pop = nativeClient.signBindPop(accountId)
        val hwJson = withContext(Dispatchers.IO) { collectLocalAndroidHardware(activity).toJson() }
        val ok = runCatching {
            HubAccountClient.bindDevice(
                hubHttp = hubHttp,
                token = authToken,
                deviceId = localDeviceId,
                hostname = deviceModelName,
                publicKeyHex = pop?.publicKeyHex,
                bindTimestamp = pop?.bindTimestamp,
                bindSignatureHex = pop?.bindSignatureHex,
                hardware = hwJson,
            )
        }.isSuccess
        if (ok) boundSessionKey = bindKey
        return ok
    }

    // Track real 5G/cellular transport state and forward network changes to native QUIC engine.
    // Handles onLost + waits/debounces until NET_CAPABILITY_VALIDATED before triggering reconnect.
    DisposableEffect(activity, nativeClient) {
        val cm = activity.getSystemService(Context.CONNECTIVITY_SERVICE) as? ConnectivityManager
        // Snapshot once before registration. Callback events carry their own capabilities.
        val initialNetwork = runCatching { cm?.activeNetwork }
        val initialCaps = initialNetwork.getOrNull()?.let { runCatching { cm?.getNetworkCapabilities(it) }.getOrNull() }
        nativeClient.setCellularNetwork(initialCaps?.hasTransport(NetworkCapabilities.TRANSPORT_CELLULAR) == true)
        val networkOwner = LifecycleCallbackFence()
        var registered = false
        val networkState = DefaultNetworkState<Network>(
            initiallyOffline = cm != null && initialNetwork.isSuccess && initialNetwork.getOrNull() == null,
            initialNetwork = initialNetwork.getOrNull(),
        )
        var notifyJob: kotlinx.coroutines.Job? = null

        fun acceptNetworkEvent(event: () -> DefaultNetworkState.Change?) {
            if (!networkOwner.current()) return
            scope.launch {
                if (!networkOwner.current()) return@launch
                val change = event() ?: return@launch
                notifyJob?.cancel()
                change.cellular?.let { cell ->
                    networkOwner.emit { nativeClient.setCellularNetwork(cell) }
                }
                val timer = change.timer ?: return@launch
                notifyJob = scope.launch {
                    delay(timer.delayMs)
                    if (networkState.consume(timer)) {
                        withContext(Dispatchers.IO) {
                            networkOwner.emit { nativeClient.notifyNetworkChanged() }
                        }
                    }
                }
            }
        }

        val cb = object : ConnectivityManager.NetworkCallback() {
            override fun onAvailable(network: Network) {
                acceptNetworkEvent { networkState.available(network) }
            }

            override fun onCapabilitiesChanged(network: Network, networkCapabilities: NetworkCapabilities) {
                val cell = networkCapabilities.hasTransport(NetworkCapabilities.TRANSPORT_CELLULAR)
                val internet = networkCapabilities.hasCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)
                val valid = networkCapabilities.hasCapability(NetworkCapabilities.NET_CAPABILITY_VALIDATED)
                acceptNetworkEvent { networkState.capabilities(network, cell, internet, valid) }
            }

            override fun onLinkPropertiesChanged(network: Network, properties: LinkProperties) {
                val addresses = properties.linkAddresses.map { it.address }
                    .filterNot { it.isLoopbackAddress || it.isLinkLocalAddress || it.isAnyLocalAddress }
                // IPv6 privacy addresses can rotate while the route is stable.
                val ipv4 = addresses.filterIsInstance<Inet4Address>().mapNotNull { it.hostAddress }.sorted()
                val gateways = properties.routes.filter { it.isDefaultRoute }
                    .mapNotNull { it.gateway?.hostAddress }.sorted()
                val signature = "${properties.interfaceName}|$ipv4|$gateways"
                acceptNetworkEvent { networkState.route(network, signature, addresses.isNotEmpty()) }
            }

            override fun onLost(network: Network) {
                acceptNetworkEvent { networkState.lost(network) }
            }
        }
        if (cm != null && Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) {
            registered = runCatching {
                cm.registerDefaultNetworkCallback(cb)
                true
            }.getOrDefault(false)
        }
        onDispose {
            networkOwner.retire()
            notifyJob?.cancel()
            if (registered) runCatching { cm?.unregisterNetworkCallback(cb) }
        }
    }

    // Lifecycle-aware 25s mobile device presence heartbeat (remote video pause/resume & keep-alive
    // are owned solely by RemoteWorkspaceShell's single LifecycleEventObserver to prevent dual-IDR storms)
    var isAppStarted by remember {
        mutableStateOf(activity.lifecycle.currentState.isAtLeast(Lifecycle.State.STARTED))
    }
    val curAuthToken by rememberUpdatedState(authToken)
    val curHubHttp by rememberUpdatedState(hubHttp)
    val curLocalDeviceId by rememberUpdatedState(localDeviceId)
    val curActiveRemoteTargetId by rememberUpdatedState(activeRemoteTargetId)
    val curActiveRemoteName by rememberUpdatedState(activeRemoteName)
    val curIsConnectedForLifecycle by rememberUpdatedState(isConnected)
    val curDormantSnapshot by rememberUpdatedState(dormantSessionSnapshot)
    DisposableEffect(activity, nativeClient) {
        val observer = LifecycleEventObserver { _, event ->
            when (event) {
                Lifecycle.Event.ON_START -> {
                    isAppStarted = true
                }
                Lifecycle.Event.ON_RESUME -> {
                    permissionController.refresh(activity)
                }
                Lifecycle.Event.ON_STOP -> {
                    isAppStarted = false
                    if (curActiveRemoteTargetId == null) {
                        releaseLanDiscoveryMulticastLock()
                    }
                    val inAndroidPip = Build.VERSION.SDK_INT >= Build.VERSION_CODES.N &&
                        activity.isInPictureInPictureMode
                    val mainAct = activity as? MainActivity
                    val mainPip = mainAct?.isInPipModeState == true
                    val ctrl = mainAct?.activeRemoteController
                    val activeTid = curActiveRemoteTargetId
                    if (activeTid != null &&
                        !inAndroidPip &&
                        !mainPip &&
                        !activity.isChangingConfigurations &&
                        curIsConnectedForLifecycle &&
                        curDormantSnapshot == null &&
                        ctrl?.isExiting != true &&
                        ctrl?.isAssistSession != true
                    ) {
                        saveLastActiveSession(prefs, activeTid, curActiveRemoteName)
                    }
                    enqueueMobileFileAgentOp { MobileFileAgent.stop() }
                    val tok = curAuthToken
                    val hub = curHubHttp
                    val devId = curLocalDeviceId
                    if (tok.isNotBlank() && devId.startsWith("QL-")) {
                        kotlinx.coroutines.CoroutineScope(
                            kotlinx.coroutines.SupervisorJob() + Dispatchers.IO,
                        ).launch {
                            runCatching { HubAccountClient.heartbeatDevice(hub, tok, devId, online = false) }
                        }
                    }
                }
                else -> Unit
            }
        }
        activity.lifecycle.addObserver(observer)
        onDispose {
            releaseLanDiscoveryMulticastLock()
            activity.lifecycle.removeObserver(observer)
        }
    }

    fun refreshDevices(silent: Boolean = false) {
        if (authToken.isBlank()) return
        scope.launch {
            if (!silent) refreshing = true
            // Run bind asynchronously so listing devices never stalls behind a serial bind RTT.
            scope.launch { runCatching { ensureDeviceBound() } }
            runCatching {
                HubAccountClient.listMyDevices(hubHttp, authToken)
            }.onSuccess { rawList ->
                val nowMs = System.currentTimeMillis()
                recentlyRemovedIds.entries.removeAll { it.value <= nowMs }
                val list = rawList
                    .filterNot { recentlyRemovedIds.containsKey(it.deviceId) }
                    .map { d -> if (isAppStarted && d.deviceId == localDeviceId) d.copy(online = true) else d }
                devices = list
                hasLoadedOnce = true
                selectedDevice?.let { cur ->
                    val updated = list.firstOrNull { it.deviceId == cur.deviceId }
                    if (updated != null) {
                        selectedDevice = updated
                    } else if (recentlyRemovedIds.containsKey(cur.deviceId)) {
                        selectedDevice = null
                    }
                }
            }.onFailure { err ->
                hasLoadedOnce = true
                if (!silent && activeRemoteTargetId == null) {
                    showToast(sanitizeNetworkErrorMessage(err, "刷新设备失败"))
                }
            }
            refreshing = false
        }
    }

    LaunchedEffect(authToken, hubHttp, localDeviceId, isAppStarted) {
        if (authToken.isBlank() || !localDeviceId.startsWith("QL-") || !isAppStarted) {
            enqueueMobileFileAgentOp { MobileFileAgent.stop() }
            return@LaunchedEffect
        }
        val appCtx = activity.applicationContext
        val startHub = hubHttp
        val startTok = authToken
        val startDevId = localDeviceId
        enqueueMobileFileAgentOp {
            MobileFileAgent.start(startHub, startTok, startDevId, appCtx, nativeClient)
        }
        try {
            var boundOk = ensureDeviceBound()
            var firstHeartbeat = true
            while (true) {
                if (!boundOk) {
                    boundOk = ensureDeviceBound()
                }
                if (boundOk) {
                    val hwJson = withContext(Dispatchers.IO) { collectLocalAndroidHardware(activity).toJson() }
                    val outcome = runCatching {
                        HubAccountClient.heartbeatDevice(
                            hubHttp = hubHttp,
                            token = authToken,
                            deviceId = localDeviceId,
                            online = true,
                            hardware = hwJson,
                        )
                    }.getOrNull()
                    when (outcome) {
                        HubAccountClient.HeartbeatOutcome.UNSUPPORTED_ROUTE -> break
                        HubAccountClient.HeartbeatOutcome.DEVICE_MISSING -> {
                            boundSessionKey = ""
                            boundOk = false
                        }
                        HubAccountClient.HeartbeatOutcome.OK -> {
                            devices = devices.map { if (it.deviceId == localDeviceId) it.copy(online = true) else it }
                            if (selectedDevice?.deviceId == localDeviceId) {
                                selectedDevice = selectedDevice?.copy(online = true)
                            }
                            if (firstHeartbeat) {
                                firstHeartbeat = false
                                refreshDevices(silent = true)
                            }
                        }
                        null -> Unit
                    }
                }
                delay(40_000L)
            }
        } finally {
            enqueueMobileFileAgentOp { MobileFileAgent.stop() }
        }
    }

    // Periodic device list auto-refresh + relay policy sync while logged in and not in remote session
    LaunchedEffect(authToken, hubHttp, activeRemoteTargetId) {
        if (authToken.isNotBlank() && activeRemoteTargetId == null) {
            // Fire device list refresh concurrently with hub health probe at t=0ms (eliminates serial RTT).
            refreshDevices(silent = false)
            runCatching { HubAccountClient.health(hubHttp) }.onSuccess { h ->
                allowPureRelay = h.allowPureRelay
                allowCfRelay = h.allowCfRelay
                nativeClient.setAllowPureRelay(h.allowPureRelay)
                nativeClient.setAllowCfRelay(h.allowCfRelay)
                if (!h.allowPureRelay && forceRelay) {
                    forceRelay = false
                    prefs.edit().putBoolean("force_relay", false).apply()
                }
            }
            var tick = 0
            while (true) {
                delay(10_000)
                tick++
                refreshDevices(silent = true)
                if (tick % 6 == 0) {
                    runCatching { HubAccountClient.health(hubHttp) }.onSuccess { h ->
                        allowPureRelay = h.allowPureRelay
                        allowCfRelay = h.allowCfRelay
                        nativeClient.setAllowPureRelay(h.allowPureRelay)
                        nativeClient.setAllowCfRelay(h.allowCfRelay)
                        if (!h.allowPureRelay && forceRelay) {
                            forceRelay = false
                            prefs.edit().putBoolean("force_relay", false).apply()
                        }
                    }
                }
            }
        }
    }

    fun checkAppUpdate(manual: Boolean) {
        if (checkingUpdate) return
        checkingUpdate = true
        scope.launch {
            runCatching {
                AppUpdater.fetchLatestUpdate()
            }.onSuccess { manifest ->
                val latest = manifest.version.trim()
                if (AppUpdater.isNewerVersion(latest, currentAppVersion)) {
                    if (!manual && !manifest.mandatory) {
                        val skipped = prefs.getString("skipped_update_version", "").orEmpty().trim()
                        if (skipped == latest || dismissedUpdateVersion == latest) {
                            checkingUpdate = false
                            return@onSuccess
                        }
                    }
                    pendingUpdateManifest = manifest
                } else if (manual) {
                    showToast("当前已是最新版本 v$currentAppVersion")
                }
            }.onFailure { err ->
                if (manual) {
                    showToast(sanitizeNetworkErrorMessage(err, "检查更新失败，请稍后重试"))
                }
            }
            checkingUpdate = false
        }
    }

    // Automatic silent update check on startup + every 4 hours when autoCheckUpdate is enabled
    LaunchedEffect(hubHttp, autoCheckUpdate, activeRemoteTargetId) {
        if (!autoCheckUpdate || activeRemoteTargetId != null) return@LaunchedEffect
        delay(2_500)
        while (true) {
            if (activeRemoteTargetId == null) {
                checkAppUpdate(manual = false)
            }
            delay(4L * 60L * 60L * 1000L)
        }
    }

    var nudgingDeviceId by remember { mutableStateOf<String?>(null) }
    var pendingPowerConfirm by remember { mutableStateOf<Pair<AccountDevice, String>?>(null) }
    val localDisplayName = remember(devices, localDeviceId, deviceModelName) {
        devices.firstOrNull { it.deviceId == localDeviceId }?.label?.takeIf { it.isNotBlank() }
            ?: deviceModelName.ifBlank { "Android 设备" }
    }

    fun nudgeDevice(dev: AccountDevice) {
        if (authToken.isBlank() || nudgingDeviceId == dev.deviceId) return
        nudgingDeviceId = dev.deviceId
        scope.launch {
            runCatching {
                HubAccountClient.nudgeDevice(
                    hubHttp = hubHttp,
                    token = authToken,
                    targetDeviceId = dev.deviceId,
                    fromDeviceId = localDeviceId,
                    fromName = localDisplayName,
                )
            }.onSuccess { res ->
                if (res.free) {
                    showToast(res.message.ifBlank { "设备当前空闲，可直接连接" })
                    refreshDevices(silent = true)
                } else {
                    showToast(res.message.ifBlank { "已提醒正在控制此设备的「${dev.controllerLabel}」" })
                }
            }.onFailure { err ->
                showToast(sanitizeNetworkErrorMessage(err, "提醒发送失败"))
            }
            delay(3200)
            if (nudgingDeviceId == dev.deviceId) nudgingDeviceId = null
        }
    }

    DisposableEffect(activity, remoteController) {
        val mainAct = activity as? MainActivity
        mainAct?.activeRemoteController = remoteController
        onDispose {
            if (mainAct?.activeRemoteController === remoteController) {
                remoteController.micActive = false
                mainAct.activeRemoteController = null
                mainAct.hasLiveRemoteSession = false
                mainAct.activeRemoteTargetIdForLifecycle = null
                mainAct.activeRemoteNameForLifecycle = ""
                mainAct.remoteBackgroundPausedByPipDismiss = false
            }
        }
    }
    SideEffect {
        (activity as? MainActivity)?.let { mainAct ->
            mainAct.hasLiveRemoteSession =
                activeRemoteTargetId != null && isConnected && dormantSessionSnapshot == null && !remoteController.isExiting
            mainAct.activeRemoteTargetIdForLifecycle = activeRemoteTargetId
            mainAct.activeRemoteNameForLifecycle = activeRemoteName
        }
    }
    var pendingLaunchAppTarget by remember { mutableStateOf<String?>(null) }
    LaunchedEffect(nativeClient, remoteController) { registerAccountListener() }
    LaunchedEffect(allowPureRelay, allowCfRelay) {
        remoteController.allowPureRelay = allowPureRelay
        remoteController.allowCfRelay = allowCfRelay
        nativeClient.setAllowPureRelay(allowPureRelay)
        nativeClient.setAllowCfRelay(allowCfRelay)
    }

    // Active remote control lease heartbeat + real-time incoming nudge capsule delivery ("C 想控制此设备")
    // Only heartbeat while genuinely connected (never keep a device stuck in "被控中" after disconnect/error!)
    LaunchedEffect(activeRemoteTargetId, authToken, isConnected) {
        val tid = activeRemoteTargetId ?: return@LaunchedEffect
        if (authToken.isBlank() || localDeviceId.isBlank() || !isConnected) return@LaunchedEffect
        while (activeRemoteTargetId == tid && isConnected) {
            delay(5_000)
            val res = HubAccountClient.controlSession(
                hubHttp = hubHttp,
                token = authToken,
                targetDeviceId = tid,
                action = "heartbeat",
                controllerDeviceId = localDeviceId,
                controllerName = localDisplayName,
            )
            val nudges = res?.nudges.orEmpty()
            if (nudges.isNotEmpty()) {
                val latest = nudges.last()
                val sender = latest.fromName.ifBlank { "另一台设备" }
                remoteController.controlNudgeBanner = "$sender 想控制此设备"
                val vib = activity.getSystemService(Context.VIBRATOR_SERVICE) as? Vibrator
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                    vib?.vibrate(VibrationEffect.createOneShot(28L, 120))
                } else {
                    @Suppress("DEPRECATION")
                    vib?.vibrate(28L)
                }
            }
        }
    }

    // Elapsed timer during active remote session
    LaunchedEffect(activeRemoteTargetId, isConnected) {
        if (activeRemoteTargetId != null && isConnected) {
            val startMs = System.currentTimeMillis()
            while (true) {
                delay(1000)
                val sec = ((System.currentTimeMillis() - startMs) / 1000L).toInt()
                telemetry = telemetry.copy(elapsedSec = sec)
            }
        }
    }

    var detailFileTransferTarget by remember { mutableStateOf<AccountDevice?>(null) }
    var detailTerminalTarget by remember { mutableStateOf<AccountDevice?>(null) }
    var detailMoreToolsTarget by remember { mutableStateOf<AccountDevice?>(null) }
    var pendingWolMacDevice by remember { mutableStateOf<AccountDevice?>(null) }
    var wolMacInput by remember { mutableStateOf("") }
    val detailToolOrder = remember {
        mutableStateListOf("files", "viewOnly", "terminal", "wol", "reboot", "shutdown")
    }

    fun removeDevice(dev: AccountDevice, clearSelected: Boolean = false) {
        val targetId = dev.deviceId
        if (targetId == localDeviceId) {
            showToast("本机设备不可移除")
            return
        }
        showToast("正在移除设备...")
        scope.launch {
            runCatching {
                HubAccountClient.unbindDevice(hubHttp, authToken, targetId)
            }.onSuccess {
                recentlyRemovedIds[targetId] = System.currentTimeMillis() + 15_000L
                devices = devices.filterNot { it.deviceId == targetId }
                if (clearSelected || selectedDevice?.deviceId == targetId) {
                    selectedDevice = null
                }
                showToast("已从账号中移除设备")
                refreshDevices(silent = true)
            }.onFailure {
                showToast("移除失败：${sanitizeNetworkErrorMessage(it, "请稍后重试")}")
            }
        }
    }

    fun triggerWolForDevice(dev: AccountDevice) {
        scope.launch {
            val savedMac = prefs.getString("wol_mac_${dev.deviceId}", "").orEmpty().trim()
            val resolvedRaw = savedMac.ifBlank {
                fetchDeviceMacAddressFromHub(hubHttp, authToken, dev.deviceId).orEmpty().trim()
            }
            val macBytes = parseWolMacBytes(resolvedRaw)
            if (macBytes == null) {
                wolMacInput = resolvedRaw
                pendingWolMacDevice = dev
                return@launch
            }
            val formatted = formatWolMac(macBytes)
            if (savedMac.isBlank()) {
                prefs.edit().putString("wol_mac_${dev.deviceId}", formatted).apply()
            }
            sendWolMagicPacket(activity, macBytes)
                .onSuccess { count -> showToast("已向 $formatted 发送 WoL 魔术包（${count} 路广播）") }
                .onFailure { err -> showToast("WoL 发送失败：${sanitizeNetworkErrorMessage(err, "请检查局域网连接")}") }
        }
    }

    fun exitRemoteSession(immediate: Boolean = false) {
        val exitStamp = leaseOps.nextIntent()
        releaseLanDiscoveryMulticastLock()
        QlinkKeepAliveService.syncSessionState(activity, sessionActive = false, micActive = false)
        dormantSessionSnapshot = null
        isAutoResumingFromDormant = false
        coldStartResumeSession = null
        clearLastActiveSession(prefs)
        val prevTarget = activeRemoteTargetId
        val tok = authToken
        val hub = hubHttp
        val localId = localDeviceId
        val localName = localDisplayName
        if (!prevTarget.isNullOrBlank() && tok.isNotBlank() && localId.isNotBlank()) {
            val releaseScope = if (immediate) {
                kotlinx.coroutines.CoroutineScope(kotlinx.coroutines.SupervisorJob() + Dispatchers.IO)
            } else {
                scope
            }
            releaseScope.launch {
                runCatching {
                    leaseOps.forTarget(prevTarget, exitStamp) {
                        HubAccountClient.controlSession(
                            hubHttp = hub,
                            token = tok,
                            targetDeviceId = prevTarget,
                            action = "release",
                            controllerDeviceId = localId,
                            controllerName = localName,
                        )
                    }
                }
                if (!immediate) {
                    refreshDevices(silent = true)
                }
            }
        }
        (activity as? MainActivity)?.apply {
            remoteInputPassthroughActive = false
            hasLiveRemoteSession = false
            activeRemoteTargetIdForLifecycle = null
            activeRemoteNameForLifecycle = ""
            remoteBackgroundPausedByPipDismiss = false
            resetGamepadState()
        }
        // Phase 1: Suppress connecting overlay & overlays, restore portrait upfront, and dissolve
        // remote layer cleanly over solid Home screen (zero cross-fade ghosting / double-rotation flash!).
        val pendingExitToast = remoteController.inlineToast
        remoteController.inlineToast = null
        remoteController.isExiting = !immediate
        remoteController.micActive = false
        remoteController.showKeyboard = false
        remoteController.showDrawer = false
        remoteController.authChallengeRequired = false
        remoteController.authRejectedMessage = null
        remoteController.controlNudgeBanner = null
        if (!pendingExitToast.isNullOrBlank()) {
            showToast(pendingExitToast)
        }
        sessionRelayBoost = false
        remoteController.forceRelayBoost = false
        if (remoteController.isLandscape) {
            remoteController.isLandscape = false
            runCatching { activity.requestedOrientation = ActivityInfo.SCREEN_ORIENTATION_UNSPECIFIED }
        }
        activeRemoteTargetId = null

        // Phase 2: Tear down decoder, audio & native QUIC session.
        // On KeepAlive `[立即断开]`, skip the 165ms dissolve delay so Android App Freezer never suspends teardown.
        val exitingGeneration = remoteSessionGenRef.getAndIncrement()
        val exitGen = exitingGeneration + 1L
        val retiringAudio = audioPlayer.getAndSet(null)
        mediaIngress.begin(remoteSessionGenRef.get())
        retireDecoderSurface()
        // Always clean up this exact session, even when the animation is cancelled.
        kotlinx.coroutines.CoroutineScope(Dispatchers.IO).launch {
            runCatching { nativeClient.disconnectIfCurrent(exitingGeneration) }
            runCatching { retiringAudio?.release() }
        }
        if (immediate) {
            isConnected = false
            hasFirstVideoFrame = false
            remoteController.isExiting = false
            runCatching { activity.requestedOrientation = ActivityInfo.SCREEN_ORIENTATION_UNSPECIFIED }
            return
        }
        scope.launch {
            kotlinx.coroutines.delay(165L)
            val stillExited = (remoteSessionGenRef.get() == exitGen && activeRemoteTargetId == null)
            if (stillExited) {
                isConnected = false
                hasFirstVideoFrame = false
                remoteController.isExiting = false
                runCatching { activity.requestedOrientation = ActivityInfo.SCREEN_ORIENTATION_UNSPECIFIED }
            }
        }
    }

    fun startRemoteSession(
        targetId: String,
        title: String,
        viewOnly: Boolean = false,
        muteOverride: Boolean? = null,
        forceRelayOverride: Boolean? = null,
        relayAssistOverride: Boolean? = null,
        assistCode: String? = null,
        preserveAssistCode: Boolean = false,
        launchAppTarget: String? = null,
        forceTakeover: Boolean = false,
        isDormantResume: Boolean = false,
        isAssistSession: Boolean = false,
    ) {
        // Known file-only devices are not desktop targets even when their
        // heartbeat/file service is online. Unknown assist IDs still go
        // through the existing authenticated native handshake.
        val known = devices.firstOrNull { it.deviceId == targetId || it.shortId == targetId }
        val recovering = (preserveAssistCode && activeRemoteTargetId == targetId) || isDormantResume
        val block = desktopEntryBlock(known, targetId, localDeviceId,
            recovery = recovering, unknownAssist = isAssistSession || !assistCode.isNullOrBlank())
        if (block != null) {
            showToast(when (block) {
                DesktopEntryBlock.SELF -> "不能远程连接本机"
                DesktopEntryBlock.FILE_ONLY -> "该设备支持文件传输，暂不支持桌面控制"
                DesktopEntryBlock.DISABLED -> "该设备未开放远程控制"
                DesktopEntryBlock.UNKNOWN -> "暂未确认该设备支持桌面控制"
                DesktopEntryBlock.NOT_LIVE -> "被控端未在线"
            })
            return
        }
        if (targetId != activeRemoteTargetId) remoteController.micActive = false
        val startStamp = leaseOps.nextIntent()
        scope.launch {
            if (!isDormantResume) {
                dormantSessionSnapshot = null
                isAutoResumingFromDormant = false
            }
            coldStartResumeSession = null
            val effectiveAssistSession = if (preserveAssistCode) {
                remoteController.isAssistSession || isAssistSession
            } else {
                isAssistSession || !assistCode.isNullOrBlank()
            }
            if (!preserveAssistCode && !effectiveAssistSession && authToken.isNotBlank() && localDeviceId.isNotBlank()) {
                ensureDeviceBound()
                if (!leaseOps.current(startStamp)) return@launch
                if (forceTakeover) {
                    leaseOps.forTarget(targetId, startStamp) {
                        HubAccountClient.controlSession(
                            hubHttp = hubHttp,
                            token = authToken,
                            targetDeviceId = targetId,
                            action = "force_disconnect",
                            controllerDeviceId = localDeviceId,
                            controllerName = localDisplayName,
                        )
                    }
                }
                val lease = leaseOps.forTarget(targetId, startStamp) {
                    HubAccountClient.controlSession(
                        hubHttp = hubHttp,
                        token = authToken,
                        targetDeviceId = targetId,
                        action = "acquire",
                        controllerDeviceId = localDeviceId,
                        controllerName = localDisplayName,
                    )
                }
                if (!leaseOps.current(startStamp)) {
                    if (lease != null && !lease.busy) leaseOps.forTarget(targetId, startStamp) {
                        HubAccountClient.controlSession(hubHttp, authToken, targetId, "release", localDeviceId, localDisplayName)
                    }
                    return@launch
                }
                if (!forceTakeover && lease != null && lease.busy) {
                    val holder = lease.controlledByName.ifBlank { "另一台设备" }
                    if (isDormantResume) {
                        isAutoResumingFromDormant = false
                        remoteController.connectionFailed = true
                        sessionStatus = "设备正在被「$holder」控制中"
                    }
                    showToast("设备正在被「$holder」控制中，可点击提醒对方或强制接管")
                    refreshDevices(silent = true)
                    return@launch
                }
            }
            if (!leaseOps.current(startStamp)) return@launch
            val canUseRelay = allowPureRelay || allowCfRelay
            if (forceRelayOverride == true && !canUseRelay) {
                isAutoResumingFromDormant = false
                showToast("中转服务维护中，暂不可用")
                return@launch
            }
            // Strictly separate Forced Relay (Settings `forceRelay` / explicit override) from
            // Relay-Assisted P2P ("优化连接" in-session drawer toggle).
            val effectiveForceRelay = when (forceRelayOverride) {
                true -> canUseRelay
                false -> false
                null -> allowPureRelay && forceRelay
            }
            val effectiveRelayAssist = (relayAssistOverride ?: false) && !effectiveForceRelay
            recordRecentConnection(activity, targetId, title)
            sessionRelayBoost = effectiveRelayAssist
            remoteController.isExiting = false
            activeRemoteTargetId = targetId
            activeRemoteName = title
            activeViewOnly = viewOnly
            pendingLaunchAppTarget = launchAppTarget?.trim()?.takeIf { it.isNotEmpty() }
            audioMuted = muteOverride ?: defaultMuted
            audioMutedRef.set(audioMuted)
            val sessionAudio = LowLatencyAudioPlayer()
            audioPlayer.getAndSet(sessionAudio)?.let { previous ->
                kotlinx.coroutines.CoroutineScope(Dispatchers.IO).launch { previous.release() }
            }
            // Always update assist code on fresh session; preserve active code during in-session relay reconnect
            if (!preserveAssistCode) {
                nativeClient.setAssistCode(assistCode)
            }
            nativeClient.setSenderName(localDisplayName)
            nativeClient.setForceTakeover(forceTakeover)
            val preservedInputMode = if (isDormantResume) remoteController.inputMode else null
            remoteController.reloadPrefsFromStorage()
            if (preservedInputMode != null) {
                remoteController.inputMode = preservedInputMode
            }
            remoteController.isAssistSession = effectiveAssistSession
            if (!effectiveAssistSession) {
                saveLastActiveSession(prefs, targetId, title)
            }
            (activity as? MainActivity)?.remoteBackgroundPausedByPipDismiss = false
            remoteController.loadDeviceQuality(targetId)
            remoteController.allowPureRelay = allowPureRelay
            remoteController.allowCfRelay = allowCfRelay
            remoteController.viewOnly = viewOnly
            remoteController.soundEnabled = !audioMuted
            remoteController.forceRelayBoost = effectiveRelayAssist
            remoteController.showDrawer = false
            remoteController.showKeyboard = false
            remoteController.isPipMode = false
            remoteController.authChallengeRequired = false
            remoteController.authRejectedMessage = null
            remoteController.controlNudgeBanner = null
            remoteController.inlineToast = null
            remoteController.toolbarCollapsed = (remoteController.autoHideToolbar == AutoHideToolbarMode.ALWAYS)
            (activity as? MainActivity)?.remoteInputPassthroughActive = !viewOnly
            val sessionGen = remoteSessionGenRef.incrementAndGet()
            mediaIngress.begin(remoteSessionGenRef.get())
            isConnected = false
            hasFirstVideoFrame = false
            remoteController.connectionFailed = false
            retireDecoderSurface()
            remoteController.lastVideoFrameAtMs = 0L
            remoteController.lastTelemetryAtMs = 0L
            remoteController.lastExtendedTelemetryElapsed = -10_000L
            telemetry = TelemetryState(routeName = "连接中")
            remoteController.telemetry = ExtendedTelemetry(routeName = "连接中", isRelayOnly = false)
            sessionStatus = "连接信令服务..."
            nativeClient.setCellularNetwork(isCellularNetworkActive(activity))
            if (!effectiveForceRelay) {
                beginLanDiscoveryMulticastLock()
            } else {
                releaseLanDiscoveryMulticastLock()
            }
            val wsUrl = HubAccountClient.httpToWs(hubHttp)
            val attempt = MediaAttemptGate()
            nativeClient.connect(
                generation = sessionGen,
                hubUrl = wsUrl,
                targetId = targetId,
                stunAddr = null,
                forceRelay = effectiveForceRelay,
                relayAssist = effectiveRelayAssist,
                allowPureRelay = allowPureRelay,
                allowCfRelay = allowCfRelay,
                listener = object : QlinkListener {
                override fun onState(stateCode: Int, route: String, detail: String) {
                    if (remoteSessionGenRef.get() != sessionGen) return
                    val connectedStamp = if (stateCode == QlinkNative.STATE_CONNECTED) {
                        nativeClient.captureDecoderTransport(sessionGen)?.also { mediaIngress.connected(it) }
                    } else {
                        if (stateCode == QlinkNative.STATE_CONNECTING || stateCode == QlinkNative.STATE_ERROR ||
                            stateCode == QlinkNative.STATE_DISCONNECTED
                        ) {
                            mediaIngress.close(sessionGen)
                            sessionAudio.resetForNewSession()
                        }
                        null
                    }
                    fun localizeDetail(raw: String, failure: Boolean = false): String {
                        val fallback = if (failure) "连接失败" else "连接信令服务..."
                        val t = raw.trim()
                        if (t.isEmpty()) return fallback
                        // Preserve exact Chinese stage messages emitted by Rust core directly
                        if (t.any { it.code in 0x4E00..0x9FFF }) return t
                        val low = t.lowercase()
                        return when {
                            low.contains("connecting") -> fallback
                            low.contains("timeout") || low.contains("timed out") -> "连接超时，请重试"
                            low.contains("offline") || low.contains("not found") -> "目标设备当前不在线"
                            low.contains("closed") || low.contains("disconnect") || low.contains("reset") -> "连接已断开"
                            low.contains("auth") || low.contains("code") -> if (failure) "验证失败" else "等待协助验证码验证..."
                            low.contains("relay") -> if (failure) "中转连接失败" else "正在建立加密中转通道..."
                            else -> fallback
                        }
                    }
                    activity.runOnUiThread {
                        if (remoteSessionGenRef.get() != sessionGen) return@runOnUiThread
                        when (stateCode) {
                            QlinkNative.STATE_CONNECTED -> {
                                if (connectedStamp == null || !nativeClient.stillCurrent(connectedStamp)) return@runOnUiThread
                                remoteController.bindDecoderTransport(connectedStamp)
                                attempt.connected()
                                isConnected = true
                                remoteController.connectionFailed = false
                                (activity as? MainActivity)?.hasLiveRemoteSession =
                                    activeRemoteTargetId != null && dormantSessionSnapshot == null && !remoteController.isExiting
                                if (!remoteController.isAssistSession) {
                                    saveLastActiveSession(prefs, targetId, title)
                                }
                                releaseLanDiscoveryMulticastLock(delayMs = 5_000L)
                                val effRoute = route.ifBlank { "未知" }
                                val isRelay = effRoute.contains("纯中转") || effRoute.contains("Relay", ignoreCase = true)
                                telemetry = telemetry.copy(routeName = effRoute)
                                remoteController.telemetry = remoteController.telemetry.copy(
                                    routeName = effRoute,
                                    isRelayOnly = isRelay,
                                )
                                sessionStatus = "同步桌面画面..."
                                val decNow = surfaceDecoderRef.get()
                                // Sync early frame readiness; only reset decoder if no frames have arrived yet
                                // for this session (never discard a fresh IDR that already started decoding!).
                                if (decNow != null && decNow.hasReadyFirstFrame()) {
                                    hasFirstVideoFrame = true
                                    isAutoResumingFromDormant = false
                                }
                                if (decNow == null || !decNow.hasReceivedFrames()) {
                                    nativeClient.decoderIdr(connectedStamp)
                                }
                                val appTarget = pendingLaunchAppTarget
                                if (!appTarget.isNullOrBlank()) {
                                    pendingLaunchAppTarget = null
                                    nativeClient.sendHostCommand(
                                        QlinkNative.HOST_ACTION_LAUNCH_APP,
                                        true,
                                        appTarget,
                                    )
                                }
                            }
                            QlinkNative.STATE_ERROR -> {
                                if (!attempt.terminal()) return@runOnUiThread
                                remoteController.connectionFailed = true
                                isConnected = false
                                (activity as? MainActivity)?.hasLiveRemoteSession = false
                                hasFirstVideoFrame = false
                                isAutoResumingFromDormant = false
                                releaseLanDiscoveryMulticastLock()
                                QlinkKeepAliveService.syncSessionState(activity, sessionActive = false, micActive = false)
                                retireDecoderSurface()
                                sessionStatus = localizeDetail(detail, failure = true)
                                if (authToken.isNotBlank() && localDeviceId.isNotBlank()) {
                                    scope.launch {
                                        leaseOps.forTarget(targetId, startStamp) {
                                            HubAccountClient.controlSession(
                                                hubHttp = hubHttp,
                                                token = authToken,
                                                targetDeviceId = targetId,
                                                action = "release",
                                                controllerDeviceId = localDeviceId,
                                                controllerName = localDisplayName,
                                            )
                                        }
                                    }
                                }
                            }
                            QlinkNative.STATE_DISCONNECTED -> {
                                if (!attempt.terminal()) return@runOnUiThread
                                val hadError = remoteController.connectionFailed
                                remoteController.connectionFailed = true
                                isConnected = false
                                (activity as? MainActivity)?.hasLiveRemoteSession = false
                                hasFirstVideoFrame = false
                                isAutoResumingFromDormant = false
                                releaseLanDiscoveryMulticastLock()
                                QlinkKeepAliveService.syncSessionState(activity, sessionActive = false, micActive = false)
                                retireDecoderSurface()
                                val wasKicked = detail.contains("接管") || detail.contains("主动断开")
                                if (!hadError || wasKicked) sessionStatus = if (wasKicked) detail else "连接已断开"
                                if (wasKicked) {
                                    showToast(detail)
                                    exitRemoteSession()
                                } else if (authToken.isNotBlank() && localDeviceId.isNotBlank()) {
                                    scope.launch {
                                        leaseOps.forTarget(targetId, startStamp) {
                                            HubAccountClient.controlSession(
                                                hubHttp = hubHttp,
                                                token = authToken,
                                                targetDeviceId = targetId,
                                                action = "release",
                                                controllerDeviceId = localDeviceId,
                                                controllerName = localDisplayName,
                                            )
                                        }
                                    }
                                }
                            }
                            QlinkNative.STATE_CONNECTING -> {
                                // Legacy libraries reuse CONNECTING for progress. A new attempt
                                // only invalidates previously connected media, never an early IDR.
                                if (attempt.connecting()) {
                                    isConnected = false
                                    (activity as? MainActivity)?.hasLiveRemoteSession = false
                                    hasFirstVideoFrame = false
                                    remoteController.lastVideoFrameAtMs = 0L
                                    retireDecoderSurface()
                                    if (!effectiveForceRelay) beginLanDiscoveryMulticastLock()
                                }
                                remoteController.connectionFailed = false
                                sessionStatus = localizeDetail(detail)
                            }
                            QlinkNative.STATE_CONNECTING_PROGRESS -> {
                                if (!remoteController.connectionFailed && !isConnected) sessionStatus = localizeDetail(detail)
                            }
                            else -> {
                                sessionStatus = localizeDetail(detail)
                            }
                        }
                    }
                }

                override fun onVideoFrame(codec: Int, keyframe: Boolean, frameId: Int, rtpTs90k: Int, data: ByteArray) {
                    if (remoteSessionGenRef.get() != sessionGen ||
                        !mediaIngress.submit(sessionGen, codec, keyframe, rtpTs90k, data)
                    ) return
                    remoteController.lastReceivedVideoCodec = codec
                    remoteController.lastVideoFrameAtMs = System.currentTimeMillis()
                }

                override fun onAudioPcm(sampleRate: Int, channels: Int, pcm: ShortArray) {
                    if (remoteSessionGenRef.get() == sessionGen && mediaIngress.current(sessionGen) && !audioMutedRef.get()) {
                        sessionAudio.writePcm(sampleRate, channels, pcm)
                    }
                }

                override fun onTelemetry(rttMs: Float, fps: Float, kbps: Float, fecRecovered: Int, routeCode: Int) {
                    // Yield to telemetry_ex when fresh to avoid double Compose recompositions every 500ms
                    if (android.os.SystemClock.elapsedRealtime() - remoteController.lastExtendedTelemetryElapsed < 1200L) return
                    val isRelay = (routeCode == 3)
                    val rName = when (routeCode) {
                        0 -> "LAN 直连"
                        1 -> "IPv6 直连"
                        2 -> "IPv4 P2P"
                        3 -> "纯中转 (Relay)"
                        else -> "未知"
                    }
                    activity.runOnUiThread {
                        if (remoteSessionGenRef.get() != sessionGen) return@runOnUiThread
                        telemetry = telemetry.copy(
                            routeName = rName,
                            fps = fps,
                            kbps = kbps,
                            rttMs = rttMs,
                            fecRecovered = fecRecovered,
                        )
                        remoteController.lastTelemetryAtMs = System.currentTimeMillis()
                        remoteController.telemetry = remoteController.telemetry.copy(
                            routeName = rName,
                            routeCode = routeCode.takeIf { it in 0..3 },
                            isRelayOnly = isRelay,
                            fps = fps,
                            submittedFps = 0f,
                            renderedFps = remoteController.localTextureFps?.invoke(),
                            kbps = kbps,
                            rttMs = rttMs,
                            fecRecovered = fecRecovered,
                        )
                    }
                }

                override fun onEventJson(eventJson: String) {
                    if (remoteSessionGenRef.get() != sessionGen) return
                    activity.runOnUiThread {
                        if (remoteSessionGenRef.get() != sessionGen) return@runOnUiThread
                        remoteController.ingestEventJson(
                            raw = eventJson,
                            onRemoteClipboard = { txt ->
                                val cm = activity.getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager
                                cm?.setPrimaryClip(ClipData.newPlainText("Qlink", txt))
                            },
                            onRumble = { large, small ->
                                val amp = ((maxOf(large, small)).coerceIn(20, 255))
                                val vib = activity.getSystemService(Context.VIBRATOR_SERVICE) as? Vibrator
                                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                                    vib?.vibrate(VibrationEffect.createOneShot(45L, amp))
                                } else {
                                    @Suppress("DEPRECATION")
                                    vib?.vibrate(45L)
                                }
                            },
                        )
                        val rej = remoteController.authRejectedMessage
                        if (!rej.isNullOrBlank() && (rej.contains("控制中") || rej.contains("接管") || rej.contains("主动断开") || rej.contains("本机"))) {
                            showToast(rej)
                            exitRemoteSession()
                        }
                    }
                }
            }
        )
        }
    }

    fun suspendRemoteSessionToDormant() {
        val tid = activeRemoteTargetId ?: return
        if (remoteController.isExiting) return
        val suspendStamp = leaseOps.nextIntent()
        dormantSessionSnapshot = RemoteSessionSnapshot(
            targetId = tid,
            targetName = activeRemoteName.ifBlank { tid },
            viewOnly = remoteController.viewOnly,
            isLandscape = remoteController.isLandscape,
            inputMode = remoteController.inputMode,
            soundEnabled = remoteController.soundEnabled,
            relayAssist = sessionRelayBoost,
            isAssistSession = remoteController.isAssistSession,
            suspendedAtMs = System.currentTimeMillis(),
        )
        if (!remoteController.isAssistSession) {
            saveLastActiveSession(prefs, tid, activeRemoteName.ifBlank { tid })
        }
        (activity as? MainActivity)?.apply {
            hasLiveRemoteSession = false
            remoteBackgroundPausedByPipDismiss = false
        }
        remoteController.micActive = false
        remoteController.releaseAllRemoteInput()
        releaseLanDiscoveryMulticastLock()
        val retiringGeneration = remoteSessionGenRef.getAndIncrement()
        val retiringAudio = audioPlayer.getAndSet(null)
        mediaIngress.begin(remoteSessionGenRef.get())
        isConnected = false
        hasFirstVideoFrame = false
        isAutoResumingFromDormant = false
        sessionStatus = "已进入省电休眠"
        retireDecoderSurface()
        val tok = authToken
        val hub = hubHttp
        val localId = localDeviceId
        val localName = localDisplayName
        kotlinx.coroutines.CoroutineScope(kotlinx.coroutines.SupervisorJob() + Dispatchers.IO).launch {
            runCatching { nativeClient.disconnectIfCurrent(retiringGeneration) }
            runCatching { retiringAudio?.release() }
            if (tok.isNotBlank() && localId.isNotBlank()) {
                runCatching {
                    leaseOps.forTarget(tid, suspendStamp) {
                        HubAccountClient.controlSession(
                            hubHttp = hub,
                            token = tok,
                            targetDeviceId = tid,
                            action = "release",
                            controllerDeviceId = localId,
                            controllerName = localName,
                        )
                    }
                }
            }
        }
    }

    fun resumeFromDormantSession() {
        val snap = dormantSessionSnapshot ?: return
        dormantSessionSnapshot = null
        isAutoResumingFromDormant = true
        remoteController.inputMode = snap.inputMode
        if (snap.isLandscape) {
            remoteController.isLandscape = true
            runCatching {
                activity.requestedOrientation = ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE
            }
        }
        startRemoteSession(
            targetId = snap.targetId,
            title = snap.targetName,
            viewOnly = snap.viewOnly,
            muteOverride = !snap.soundEnabled,
            forceRelayOverride = null,
            relayAssistOverride = snap.relayAssist,
            preserveAssistCode = snap.isAssistSession,
            isDormantResume = true,
            isAssistSession = snap.isAssistSession,
        )
    }

    val curSuspendToDormant by rememberUpdatedState({ suspendRemoteSessionToDormant() })
    val curExitFromKeepAlive by rememberUpdatedState({ exitRemoteSession(immediate = true) })
    DisposableEffect(activity) {
        val listener = KeepAliveEventListener { event ->
            when (event) {
                KeepAliveEvent.IMMEDIATE_DISCONNECT -> curExitFromKeepAlive()
                KeepAliveEvent.GRACE_EXPIRED_SUSPEND -> curSuspendToDormant()
            }
        }
        QlinkKeepAliveService.addEventListener(listener)
        onDispose {
            QlinkKeepAliveService.removeEventListener(listener)
        }
    }

    LaunchedEffect(remoteController.viewOnly, remoteController.externalKeyboardEnabled, activeRemoteTargetId) {
        (activity as? MainActivity)?.remoteInputPassthroughActive = (activeRemoteTargetId != null && !remoteController.viewOnly)
        (activity as? MainActivity)?.remoteExternalKeyboardEnabled = remoteController.externalKeyboardEnabled
    }

    LaunchedEffect(
        remoteController.showDrawer,
        remoteController.showKeyboard,
        remoteController.keyboardActiveTab,
        remoteController.keyboardLocalDialogOpen,
        remoteController.showFileTransferModal,
        remoteController.showTerminalModal,
        remoteController.showPortForwardModal,
        remoteController.showKeymapEditor,
        remoteController.authChallengeRequired,
        remoteController.showGuideOverlay,
        detailFileTransferTarget,
        detailTerminalTarget,
        detailMoreToolsTarget,
        pendingTakeoverDevice,
        pendingPowerConfirm,
        pendingWolMacDevice,
    ) {
        val imeTabOpen = remoteController.showKeyboard && remoteController.keyboardActiveTab == 0
        val keyboardBlocksHardware = imeTabOpen ||
            (remoteController.showKeyboard && remoteController.keyboardLocalDialogOpen)
        (activity as? MainActivity)?.remoteImeTabActive = imeTabOpen
        (activity as? MainActivity)?.remoteLocalInputBlocked = (
            remoteController.showDrawer ||
                keyboardBlocksHardware ||
                remoteController.showFileTransferModal ||
                remoteController.showTerminalModal ||
                remoteController.showPortForwardModal ||
                remoteController.showKeymapEditor ||
                remoteController.authChallengeRequired ||
                remoteController.showGuideOverlay ||
                detailFileTransferTarget != null ||
                detailTerminalTarget != null ||
                detailMoreToolsTarget != null ||
                pendingTakeoverDevice != null ||
                pendingPowerConfirm != null ||
                pendingWolMacDevice != null
            )
    }

    BackHandler(
        enabled = activeRemoteTargetId == null && (
            detailMoreToolsTarget != null ||
                detailFileTransferTarget != null ||
                detailTerminalTarget != null ||
                showQrScanner ||
                pendingQrAuth != null ||
                selectedDevice != null ||
                (activeTab == 3 && profileSubPage != null) ||
                activeTab != 0
            )
    ) {
        when {
            detailMoreToolsTarget != null -> detailMoreToolsTarget = null
            detailFileTransferTarget != null -> detailFileTransferTarget = null
            detailTerminalTarget != null -> detailTerminalTarget = null
            showQrScanner -> showQrScanner = false
            pendingQrAuth != null -> {
                val q = pendingQrAuth
                pendingQrAuth = null
                if (q != null) scope.launch { runCatching { HubAccountClient.qrCancel(hubHttp, authToken, q.qrId) } }
            }
            selectedDevice != null -> selectedDevice = null
            activeTab == 3 && profileSubPage != null -> profileSubPage = null
            activeTab != 0 -> activeTab = 0
        }
    }

    val screenKey = when {
        activeRemoteTargetId != null -> "remote"
        authToken.isBlank() -> "login"
        showQrScanner -> "qr_scan"
        pendingQrAuth != null -> "qr_confirm"
        selectedDevice != null -> "detail"
        else -> "main"
    }

    Box(modifier = Modifier.fillMaxSize().background(BgCanvas)) {
        AnimatedContent(
            targetState = screenKey,
            transitionSpec = {
                when {
                    // Enter remote: instant canvas availability with crisp scale-fade; Exit remote: smooth shrink-fade back to device list
                    targetState == "remote" ->
                        fadeIn(tween(200)) togetherWith (fadeOut(tween(180)) + scaleOut(targetScale = 0.96f, animationSpec = tween(180)))
                    initialState == "remote" ->
                        ContentTransform(
                            targetContentEnter = EnterTransition.None,
                            initialContentExit = fadeOut(tween(140, easing = FastOutSlowInEasing)),
                            targetContentZIndex = -1f,
                        )
                    targetState == "detail" || targetState == "qr_confirm" ->
                        (slideInHorizontally(spring(stiffness = Spring.StiffnessMediumLow, dampingRatio = 0.86f)) { it / 3 } + fadeIn(tween(220))) togetherWith
                            (slideOutHorizontally(tween(200)) { -it / 6 } + fadeOut(tween(180)))
                    initialState == "detail" || initialState == "qr_confirm" ->
                        (slideInHorizontally(spring(stiffness = Spring.StiffnessMediumLow, dampingRatio = 0.86f)) { -it / 4 } + fadeIn(tween(200))) togetherWith
                            (slideOutHorizontally(tween(200)) { it / 3 } + fadeOut(tween(180)))
                    else ->
                        (fadeIn(tween(260)) + scaleIn(initialScale = 0.97f, animationSpec = spring(stiffness = Spring.StiffnessMediumLow))) togetherWith
                            (fadeOut(tween(180)) + scaleOut(targetScale = 0.98f, animationSpec = tween(180)))
                }
            },
            label = "root_screen_transition"
        ) { target ->
            when (target) {
                "remote" -> {
                    RemoteWorkspaceShell(
                        activity = activity,
                        hubWsUrl = HubAccountClient.httpToWs(hubHttp),
                        targetId = activeRemoteTargetId ?: "",
                        targetName = activeRemoteName,
                        isConnected = isConnected,
                        hasFirstVideoFrame = hasFirstVideoFrame,
                        statusText = sessionStatus,
                        controller = remoteController,
                        permissionController = permissionController,
                        isDormantSuspended = dormantSessionSnapshot != null,
                        isAutoResuming = isAutoResumingFromDormant,
                        onResumeFromDormant = { resumeFromDormantSession() },
                        onSurfaceReady = surfaceReady@{ dec ->
                            val stamp = remoteController.decoderTransport
                            if (activeRemoteTargetId == null || remoteController.isExiting || stamp == null ||
                                stamp.generation != remoteSessionGenRef.get() || !mediaIngress.attach(stamp, dec)
                            ) {
                                dec.retire()
                                return@surfaceReady
                            }
                            val prev = surfaceDecoderRef.getAndSet(dec)
                            if (prev !== dec) prev?.retire()
                            surfaceDecoder = dec
                            if (!dec.hasReceivedFrames()) nativeClient.decoderIdr(stamp)
                        },
                        onSurfaceDestroyed = { dec ->
                            // A late/double destroy from a retired TextureView cannot
                            // detach a different view's decoder.
                            if (dec != null) {
                                mediaIngress.detach(dec)
                                if (surfaceDecoderRef.compareAndSet(dec, null)) {
                                    surfaceDecoder = null
                                    hasFirstVideoFrame = false
                                }
                                dec.retire()
                            }
                        },
                        onFirstFrameReady = { dec ->
                            if (isConnected && surfaceDecoderRef.get() === dec && dec.hasReadyFirstFrame()) {
                                hasFirstVideoFrame = true
                                isAutoResumingFromDormant = false
                            }
                        },
                        onToggleAudioOutput = { enabled ->
                            audioMuted = !enabled
                            audioMutedRef.set(!enabled)
                        },
                        onToggleRelayReconnect = { useRelayAssist ->
                            val keepForcedRelay = forceRelay && allowPureRelay
                            sessionRelayBoost = if (keepForcedRelay) false else useRelayAssist
                            val tid = activeRemoteTargetId
                            if (tid != null) {
                                startRemoteSession(
                                    targetId = tid,
                                    title = activeRemoteName,
                                    viewOnly = remoteController.viewOnly,
                                    muteOverride = !remoteController.soundEnabled,
                                    forceRelayOverride = null,
                                    relayAssistOverride = useRelayAssist,
                                    preserveAssistCode = true,
                                    isAssistSession = remoteController.isAssistSession,
                                )
                            }
                        },
                        onForceRelayReconnect = {
                            sessionRelayBoost = false
                            val tid = activeRemoteTargetId
                            if (tid != null) {
                                startRemoteSession(
                                    targetId = tid,
                                    title = activeRemoteName,
                                    viewOnly = remoteController.viewOnly,
                                    muteOverride = !remoteController.soundEnabled,
                                    forceRelayOverride = true,
                                    relayAssistOverride = false,
                                    preserveAssistCode = true,
                                    isAssistSession = remoteController.isAssistSession,
                                )
                            }
                        },
                        onExit = { exitRemoteSession() },
                    )
                }

                "login" -> {
                    AndroidLoginScreen(
                        hubHttp = hubHttp,
                        onHubChanged = { newUrl ->
                            hubHttp = newUrl
                            prefs.edit().putString("hub_http", newUrl).apply()
                        },
                        onLoggedIn = { token, user ->
                            persistSession(token, user)
                            refreshDevices(silent = false)
                        },
                        onToast = ::showToast
                    )
                }

                "qr_scan" -> {
                    QrScannerScreen(
                        onVerify = { raw ->
                            runCatching { HubAccountClient.qrScan(hubHttp, authToken, raw) }
                                .map { info ->
                                    pendingQrAuth = info
                                    Unit
                                }
                                .onFailure { err ->
                                    val isUnauthorized = (err as? HubHttpException)?.statusCode == 401 ||
                                        (err.message?.contains("令牌无效") == true)
                                    if (isUnauthorized) {
                                        logout()
                                        showToast("当前登录令牌已失效，请重新登录后再扫码")
                                    }
                                }
                        },
                        onClose = { showQrScanner = false },
                        permissionController = permissionController,
                    )
                }

                "qr_confirm" -> {
                    val qr = pendingQrAuth
                    if (qr != null) {
                        QrAuthConfirmScreen(
                            info = qr,
                            onConfirm = {
                                scope.launch {
                                    runCatching { HubAccountClient.qrConfirm(hubHttp, authToken, qr.qrId) }
                                        .onSuccess {
                                            pendingQrAuth = null
                                            showToast("已授权登录")
                                            delay(1200)
                                            refreshDevices(silent = false)
                                        }
                                        .onFailure { err -> showToast(sanitizeNetworkErrorMessage(err, "授权失败")) }
                                }
                            },
                            onCancel = {
                                scope.launch { runCatching { HubAccountClient.qrCancel(hubHttp, authToken, qr.qrId) } }
                                pendingQrAuth = null
                            }
                        )
                    }
                }

                "detail" -> {
                    val dev = selectedDevice
                    if (dev != null) {
                        DeviceDetailScreen(
                            device = dev,
                            isSelf = dev.deviceId == localDeviceId,
                            localDeviceId = localDeviceId,
                            isNudging = nudgingDeviceId == dev.deviceId,
                            onNudge = { nudgeDevice(dev) },
                            onTakeover = { pendingTakeoverDevice = dev },
                            onBack = { selectedDevice = null },
                            onEnterDesktop = { viewOnly, muteOverride, relayOverride, launchAppTarget ->
                                startRemoteSession(
                                    targetId = dev.deviceId,
                                    title = dev.label,
                                    viewOnly = viewOnly,
                                    muteOverride = muteOverride,
                                    forceRelayOverride = relayOverride,
                                    launchAppTarget = launchAppTarget,
                                )
                            },
                            onToggleFavorite = {
                                scope.launch {
                                    runCatching {
                                        HubAccountClient.updateDevice(hubHttp, authToken, dev.deviceId, isFavorite = !dev.isFavorite)
                                    }.onSuccess {
                                        showToast(if (!dev.isFavorite) "已收藏" else "已取消收藏")
                                        refreshDevices(silent = true)
                                    }.onFailure { showToast(sanitizeNetworkErrorMessage(it, "操作失败")) }
                                }
                            },
                            onRename = { newAlias ->
                                scope.launch {
                                    runCatching {
                                        HubAccountClient.updateDevice(hubHttp, authToken, dev.deviceId, alias = newAlias)
                                    }.onSuccess {
                                        showToast("备注已更新")
                                        refreshDevices(silent = true)
                                    }.onFailure { showToast(sanitizeNetworkErrorMessage(it, "更新失败")) }
                                }
                            },
                            onRemove = { removeDevice(dev, clearSelected = true) },
                            onQuickAction = { msg ->
                                when (msg) {
                                    "ACTION_FILES" -> detailFileTransferTarget = dev
                                    "ACTION_TERMINAL" -> detailTerminalTarget = dev
                                    "ACTION_MORE_TOOLS" -> detailMoreToolsTarget = dev
                                    else -> showToast(msg)
                                }
                            }
                        )
                    }
                    pendingTakeoverDevice?.let { tDev ->
                        AlertDialog(
                            onDismissRequest = { pendingTakeoverDevice = null },
                            title = { Text("确认强制接管") },
                            text = { Text("「${tDev.controllerLabel}」正在控制「${tDev.label}」，确定强制接管并断开对方连接吗？") },
                            confirmButton = {
                                TextButton(
                                    onClick = {
                                        pendingTakeoverDevice = null
                                        startRemoteSession(
                                            targetId = tDev.deviceId,
                                            title = tDev.label,
                                            viewOnly = false,
                                            forceTakeover = true,
                                        )
                                    }
                                ) {
                                    Text("确认接管", color = Color(0xFFE53935), fontWeight = FontWeight.SemiBold)
                                }
                            },
                            dismissButton = {
                                TextButton(onClick = { pendingTakeoverDevice = null }) {
                                    Text("取消")
                                }
                            },
                        )
                    }
                    detailFileTransferTarget?.let { ftDev ->
                        LightFileTransferModal(
                            deviceName = ftDev.label,
                            hubWsUrl = HubAccountClient.httpToWs(hubHttp),
                            targetId = ftDev.deviceId,
                            forceRelay = if (allowPureRelay) forceRelay else false,
                            controller = remoteController,
                            onDismiss = { detailFileTransferTarget = null },
                        )
                    }
                    detailTerminalTarget?.let { termDev ->
                        RemoteTerminalModal(
                            hubWsUrl = HubAccountClient.httpToWs(hubHttp),
                            targetId = termDev.deviceId,
                            forceRelay = if (allowPureRelay) forceRelay else false,
                            controller = remoteController,
                            onDismiss = { detailTerminalTarget = null },
                        )
                    }
                    detailMoreToolsTarget?.let { mtDev ->
                        LightMoreToolsSheet(
                            online = mtDev.online,
                            toolOrder = detailToolOrder,
                            onAction = { key ->
                                detailMoreToolsTarget = null
                                when (key) {
                                    "files" -> detailFileTransferTarget = mtDev
                                    "viewOnly" -> if (mtDev.online) startRemoteSession(mtDev.deviceId, mtDev.label, viewOnly = true) else showToast("设备当前离线")
                                    "terminal" -> detailTerminalTarget = mtDev
                                    "wol" -> triggerWolForDevice(mtDev)
                                    "reboot" -> {
                                        if (!mtDev.online) {
                                            showToast("设备当前离线，无法执行重启")
                                        } else {
                                            pendingPowerConfirm = mtDev to "reboot"
                                        }
                                    }
                                    "shutdown" -> {
                                        if (!mtDev.online) {
                                            showToast("设备当前离线，无法执行关机")
                                        } else {
                                            pendingPowerConfirm = mtDev to "shutdown"
                                        }
                                    }
                                }
                            },
                            onDismiss = { detailMoreToolsTarget = null },
                        )
                    }
                    pendingPowerConfirm?.let { (pDev, pAction) ->
                        val verb = if (pAction == "reboot") "重启" else "关机"
                        AlertDialog(
                            onDismissRequest = { pendingPowerConfirm = null },
                            title = { Text("确认远程$verb") },
                            text = { Text("确定要远程$verb「${pDev.label}」吗？请确认远端重要文件已保存。") },
                            confirmButton = {
                                TextButton(
                                    onClick = {
                                        pendingPowerConfirm = null
                                        if (isConnected && activeRemoteTargetId == pDev.deviceId) {
                                            val code = if (pAction == "reboot") QlinkNative.HOST_ACTION_REBOOT else QlinkNative.HOST_ACTION_SHUTDOWN
                                            nativeClient.sendHostCommand(code, true, "")
                                            showToast("已下发${verb}指令")
                                        } else {
                                            scope.launch {
                                                runCatching {
                                                    HubAccountClient.powerDevice(
                                                        hubHttp = hubHttp,
                                                        token = authToken,
                                                        targetDeviceId = pDev.deviceId,
                                                        action = pAction,
                                                        fromDeviceId = localDeviceId,
                                                    )
                                                }.onSuccess { msg ->
                                                    showToast(msg)
                                                    delay(2500)
                                                    refreshDevices(silent = true)
                                                }.onFailure { err ->
                                                    showToast(sanitizeNetworkErrorMessage(err, "${verb}指令发送失败"))
                                                }
                                            }
                                        }
                                    }
                                ) { Text("确认$verb", color = Color(0xFFEF4444)) }
                            },
                            dismissButton = {
                                TextButton(onClick = { pendingPowerConfirm = null }) { Text("取消") }
                            },
                        )
                    }
                    pendingWolMacDevice?.let { wolDev ->
                        AlertDialog(
                            onDismissRequest = { pendingWolMacDevice = null },
                            title = { Text("远程开机 (WoL)") },
                            text = {
                                Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
                                    Text(
                                        "未获取到「${wolDev.label}」的网卡 MAC 地址，请输入局域网网卡 MAC（例如 AA:BB:CC:DD:EE:FF）并发送 102 字节魔术包：",
                                        fontSize = 13.5.sp,
                                        color = TextSecondary,
                                    )
                                    AppleTextField(
                                        value = wolMacInput,
                                        onValueChange = { wolMacInput = it },
                                        placeholder = "AA:BB:CC:DD:EE:FF",
                                        singleLine = true,
                                    )
                                }
                            },
                            confirmButton = {
                                TextButton(
                                    onClick = {
                                        val macBytes = parseWolMacBytes(wolMacInput)
                                        if (macBytes == null) {
                                            showToast("MAC 地址格式无效，请输入 12 位十六进制字符")
                                            return@TextButton
                                        }
                                        val formatted = formatWolMac(macBytes)
                                        prefs.edit().putString("wol_mac_${wolDev.deviceId}", formatted).apply()
                                        pendingWolMacDevice = null
                                        scope.launch {
                                            sendWolMagicPacket(activity, macBytes)
                                                .onSuccess { count -> showToast("已向 $formatted 发送 WoL 魔术包（${count} 路广播）") }
                                                .onFailure { err -> showToast("WoL 发送失败：${sanitizeNetworkErrorMessage(err, "请检查局域网连接")}") }
                                        }
                                    }
                                ) { Text("保存并唤醒", color = BrandBlue, fontWeight = FontWeight.SemiBold) }
                            },
                            dismissButton = {
                                TextButton(onClick = { pendingWolMacDevice = null }) { Text("取消") }
                            },
                        )
                    }
                }

                else -> {
                    val dockBackdropLayer = rememberGraphicsLayer()
                    var dockBackdropOrigin by remember { mutableStateOf(Offset.Zero) }
                    Box(modifier = Modifier.fillMaxSize()) {
                        Box(
                            modifier = Modifier
                                .fillMaxSize()
                                .liquidGlassBackdropSource(dockBackdropLayer) { dockBackdropOrigin = it }
                                .background(BgCanvas)
                                .statusBarsPadding()
                        ) {
                            AnimatedContent(
                                targetState = activeTab,
                                transitionSpec = {
                                    fadeIn(tween(220)) togetherWith fadeOut(tween(150))
                                },
                                label = "main_tab_transition"
                            ) { tab ->
                                when (tab) {
                                    0 -> ControllableDevicesTab(
                                        devices = devices,
                                        localDeviceId = localDeviceId,
                                        hasLoadedOnce = hasLoadedOnce,
                                        refreshing = refreshing,
                                        nudgingDeviceId = nudgingDeviceId,
                                        coldStartResumeSession = coldStartResumeSession,
                                        onResumeColdStartSession = { sess ->
                                            coldStartResumeSession = null
                                            val matched = devices.firstOrNull { it.deviceId == sess.deviceId }
                                            val resolvedName = matched?.label?.takeIf { it.isNotBlank() } ?: sess.deviceName
                                            startRemoteSession(
                                                targetId = sess.deviceId,
                                                title = resolvedName,
                                                viewOnly = false,
                                            )
                                        },
                                        onDismissColdStartSession = {
                                            coldStartResumeSession = null
                                            clearLastActiveSession(prefs)
                                        },
                                        onRefresh = { refreshDevices(false) },
                                        onSelectDevice = { selectedDevice = it },
                                        onNudge = { nudgeDevice(it) },
                                        onRemoveDevice = { removeDevice(it) },
                                        onScanQr = { showQrScanner = true }
                                    )
                                    1 -> RemoteAssistTab(
                                        favorites = devices.filter { it.isFavorite },
                                        onConnectPartner = { id, code ->
                                            startRemoteSession(
                                                targetId = id,
                                                title = id,
                                                viewOnly = false,
                                                assistCode = code,
                                                isAssistSession = true,
                                            )
                                        },
                                        onOpenDevice = { selectedDevice = it },
                                    )
                                    2 -> AndroidFileTransferScreen(
                                        nativeClient = nativeClient,
                                        hubHttp = hubHttp,
                                        authToken = authToken,
                                        devices = devices,
                                        localDeviceId = localDeviceId,
                                        activeTransfer = remoteController.activeFileTransfer,
                                        onClearActiveTransfer = { remoteController.activeFileTransfer = null },
                                        permissionController = permissionController,
                                        remoteController = remoteController,
                                        onToast = ::showToast
                                    )
                                    else -> ProfileTab(
                                        user = currentUser,
                                        token = authToken,
                                        deviceModel = deviceModelName,
                                        localDeviceId = localDeviceId,
                                        hubHttp = hubHttp,
                                        permissionController = permissionController,
                                        forceRelay = forceRelay,
                                        allowPureRelay = allowPureRelay,
                                        allowCfRelay = allowCfRelay,
                                        defaultMuted = defaultMuted,
                                        keepScreenOn = keepScreenOn,
                                        showHud = showHud,
                                        showMouseButtons = showMouseButtons,
                                        bgGraceSec = bgGraceSec,
                                        onBgGraceSecChanged = { sec ->
                                            bgGraceSec = QlinkKeepAliveService.writeBgGraceSec(activity, sec)
                                            showToast("后台保活宽限期已设为 ${QlinkKeepAliveService.formatGraceOptionLabel(bgGraceSec)}")
                                        },
                                        onToggleForceRelay = {
                                            if (!allowPureRelay) {
                                                showToast("中转服务维护中，暂不可用")
                                            } else {
                                                forceRelay = !forceRelay
                                                prefs.edit().putBoolean("force_relay", forceRelay).apply()
                                            }
                                        },
                                        onAllowPureRelayChanged = { allow ->
                                            allowPureRelay = allow
                                            remoteController.allowPureRelay = allow
                                            nativeClient.setAllowPureRelay(allow)
                                            if (!allow && forceRelay) {
                                                forceRelay = false
                                                prefs.edit().putBoolean("force_relay", false).apply()
                                            }
                                        },
                                        onAllowCfRelayChanged = { allow ->
                                            allowCfRelay = allow
                                            remoteController.allowCfRelay = allow
                                            nativeClient.setAllowCfRelay(allow)
                                        },
                                        onToggleDefaultMuted = {
                                            defaultMuted = !defaultMuted
                                            prefs.edit().putBoolean("default_muted", defaultMuted).apply()
                                        },
                                        onToggleKeepScreenOn = {
                                            keepScreenOn = !keepScreenOn
                                            prefs.edit().putBoolean("keep_screen_on", keepScreenOn).apply()
                                        },
                                        onToggleHud = {
                                            showHud = !showHud
                                            prefs.edit().putBoolean("show_hud", showHud).apply()
                                            remoteUiPrefs.edit().putBoolean("show_hud", showHud).apply()
                                            remoteController.showDesktopNetworkHud = showHud
                                        },
                                        onToggleMouseButtons = {
                                            showMouseButtons = !showMouseButtons
                                            prefs.edit().putBoolean("show_vmouse", showMouseButtons).apply()
                                            remoteUiPrefs.edit().putBoolean("show_mouse_buttons", showMouseButtons).apply()
                                            remoteController.showMouseButtons = showMouseButtons
                                        },
                                        onUpdateHub = { newUrl ->
                                            hubHttp = newUrl
                                            prefs.edit().putString("hub_http", newUrl).apply()
                                            showToast("已保存")
                                            refreshDevices(false)
                                        },
                                        onUserUpdated = { updated, newTok ->
                                            persistSession(newTok ?: authToken, updated)
                                        },
                                        onScanQr = { showQrScanner = true },
                                        autoCheckUpdate = autoCheckUpdate,
                                        checkingUpdate = checkingUpdate,
                                        onToggleAutoCheckUpdate = {
                                            autoCheckUpdate = !autoCheckUpdate
                                            prefs.edit().putBoolean("auto_check_update", autoCheckUpdate).apply()
                                        },
                                        onCheckUpdate = { checkAppUpdate(manual = true) },
                                        activeSubPage = profileSubPage,
                                        onChangeSubPage = { profileSubPage = it },
                                        onToast = ::showToast,
                                        onLogout = { logout() }
                                    )
                                }
                            }
                        }

                        LiquidGlassDockBar(
                            activeTab = activeTab,
                            onSelectTab = { idx ->
                                DevTelemetry.logUi("tab_select", "tab_$idx")
                                if (idx != 3) profileSubPage = null
                                activeTab = idx
                            },
                            backdropLayer = dockBackdropLayer,
                            backdropOrigin = dockBackdropOrigin,
                            brandBlue = BrandBlue,
                            textPrimary = TextPrimary,
                            iconContent = { idx, tint ->
                                when (idx) {
                                    0 -> QlinkTabDevicesIcon(tint = tint, size = 21.dp)
                                    1 -> QlinkTabAssistIcon(tint = tint, size = 19.dp)
                                    2 -> QlinkTabFolderIcon(tint = tint, size = 21.dp)
                                    else -> QlinkTabProfileIcon(tint = tint, size = 21.dp)
                                }
                            },
                            modifier = Modifier
                                .align(Alignment.BottomCenter)
                                .navigationBarsPadding()
                                .padding(horizontal = 20.dp, vertical = 12.dp)
                        )
                    }
                }
            }
        }

        pendingUpdateManifest?.let { updateManifest ->
            if (activeRemoteTargetId == null) {
                AppUpdateDialog(
                    manifest = updateManifest,
                    currentVersion = currentAppVersion,
                    onDismiss = {
                        dismissedUpdateVersion = updateManifest.version
                        pendingUpdateManifest = null
                    },
                    onSkipVersion = { ver ->
                        prefs.edit().putString("skipped_update_version", ver).apply()
                        dismissedUpdateVersion = ver
                        pendingUpdateManifest = null
                        showToast("已忽略 v$ver，可在「关于」页随时手动检查更新")
                    },
                    onToast = ::showToast,
                )
            }
        }

        DevMonitorOverlay(
            hubHttp = hubHttp,
            token = authToken,
            deviceId = nativeClient.deviceId(),
            nativeClient = nativeClient,
            onToast = ::showToast,
        )

        // Compact Bottom Floating Toast Pill (2s auto-dismiss, sits cleanly above the Liquid Glass Dock)
        AnimatedVisibility(
            visible = toastMsg != null,
            enter = slideInVertically(spring(stiffness = Spring.StiffnessMediumLow)) { it / 2 } + fadeIn(tween(160)),
            exit = slideOutVertically(tween(160)) { it / 2 } + fadeOut(tween(140)),
            modifier = Modifier
                .align(Alignment.BottomCenter)
                .navigationBarsPadding()
                .padding(bottom = 96.dp, start = 24.dp, end = 24.dp)
        ) {
            Surface(
                shape = RoundedCornerShape(999.dp),
                color = Color(0xDC181A20),
                shadowElevation = 6.dp
            ) {
                Text(
                    text = toastMsg.orEmpty(),
                    color = Color.White,
                    fontSize = 12.sp,
                    modifier = Modifier.padding(horizontal = 14.dp, vertical = 7.dp)
                )
            }
        }

        // Minimalist adaptive launch handoff cover (phones & tablets): zero artificial delay,
        // fades out as soon as background codec/telemetry bootstrap settles (max 400ms ceiling).
        var showLaunchCover by remember { mutableStateOf(true) }
        var launchCoverVisible by remember { mutableStateOf(true) }
        LaunchedEffect(Unit) {
            val startedAt = android.os.SystemClock.uptimeMillis()
            while (!((activity as? MainActivity)?.isBootstrapReady ?: true) &&
                android.os.SystemClock.uptimeMillis() - startedAt < 400L
            ) {
                delay(16L)
            }
            launchCoverVisible = false
            delay(180L)
            showLaunchCover = false
        }
        if (showLaunchCover) {
            val coverAlpha by animateFloatAsState(
                targetValue = if (launchCoverVisible) 1f else 0f,
                animationSpec = tween(durationMillis = 160),
                label = "qlink_launch_cover_alpha",
            )
            BoxWithConstraints(
                modifier = Modifier
                    .fillMaxSize()
                    .zIndex(999f)
                    .graphicsLayer { alpha = coverAlpha }
                    .background(Color.White)
            ) {
                val isTablet = maxWidth >= 600.dp && maxHeight >= 500.dp
                val isLandscape = maxWidth > maxHeight
                val yFraction = when {
                    isTablet -> 0.44f
                    isLandscape -> 0.46f
                    else -> 0.36f
                }
                val lockupWidth = (if (isTablet) 292.dp else 224.dp).coerceAtMost((maxWidth - 48.dp).coerceAtLeast(120.dp))
                val lockupHeight = lockupWidth * (260f / 900f)
                val offsetY = (maxHeight * yFraction) - (lockupHeight / 2f)
                Image(
                    painter = painterResource(id = R.drawable.qlink_launch_lockup),
                    contentDescription = "Qlink 远程",
                    contentScale = ContentScale.Fit,
                    modifier = Modifier
                        .align(Alignment.TopCenter)
                        .offset(y = offsetY.coerceAtLeast(0.dp))
                        .size(width = lockupWidth, height = lockupHeight),
                )
            }
        }
    }
}

/**
 * Official Qlink 3D mascot brand mark — automatically follows system/app Light & Dark mode.
 */
@Composable
private fun AppLogoBadge(sizeDp: Int = 56, darkStyle: Boolean? = null) {
    val useDark = darkStyle ?: isSystemInDarkTheme()
    val inf = rememberInfiniteTransition(label = "qlink_logo_anim")
    val floatY by inf.animateFloat(
        initialValue = -1.6f,
        targetValue = 1.6f,
        animationSpec = infiniteRepeatable(tween(2200, easing = FastOutSlowInEasing), RepeatMode.Reverse),
        label = "floatY"
    )
    val shape = RoundedCornerShape((sizeDp * 0.23f).dp)
    Box(
        modifier = Modifier
            .size(sizeDp.dp)
            .graphicsLayer { translationY = floatY }
            .shadow(6.dp, shape)
            .clip(shape)
            .border(
                width = 0.8.dp,
                color = if (useDark) Color(0x26FFFFFF) else Color(0x14000000),
                shape = shape,
            )
    ) {
        Image(
            painter = painterResource(if (useDark) R.drawable.qlink_logo_dark else R.drawable.qlink_logo_light),
            contentDescription = "Qlink",
            contentScale = ContentScale.Crop,
            modifier = Modifier.fillMaxSize(),
        )
    }
}

@Composable
private fun AndroidLoginScreen(
    hubHttp: String,
    onHubChanged: (String) -> Unit,
    onLoggedIn: (String, AccountUser) -> Unit,
    onToast: (String) -> Unit,
) {
    val scope = rememberCoroutineScope()
    var modeOtp by remember { mutableStateOf(true) }
    var isRegister by remember { mutableStateOf(false) }
    var resetMode by remember { mutableStateOf(false) }
    var identifier by remember { mutableStateOf("") }
    var otpCode by remember { mutableStateOf("") }
    var password by remember { mutableStateOf("") }
    var showPassword by remember { mutableStateOf(false) }
    var agreed by remember { mutableStateOf(true) }
    var busy by remember { mutableStateOf(false) }
    var countdown by remember { mutableIntStateOf(0) }
    var sentHint by remember { mutableStateOf<String?>(null) }
    var totpRequired by remember { mutableStateOf(false) }
    var totpCode by remember { mutableStateOf("") }

    fun validateEmailOnly(raw: String): String? {
        val v = raw.trim()
        if (v.isEmpty()) return "请输入邮箱地址"
        val digits = v.replace(" ", "").replace("-", "")
        if (Regex("^(1[3-9]\\d{9}|\\+[1-9]\\d{7,14})$").matches(digits)) {
            return "手机号登录暂已下线，请使用邮箱登录"
        }
        if (!Regex("^[^\\s@]+@[^\\s@]+\\.[^\\s@]+$").matches(v)) {
            return "请输入有效的邮箱地址"
        }
        return null
    }

    LaunchedEffect(countdown) {
        if (countdown > 0) {
            delay(1000)
            countdown -= 1
        }
    }

    val imeBottomPx = androidx.compose.foundation.layout.WindowInsets.ime
        .getBottom(androidx.compose.ui.platform.LocalDensity.current)

    Box(
        modifier = Modifier
            .fillMaxSize()
            .background(Color(0xFFF5F6FA))
            .statusBarsPadding()
            .navigationBarsPadding()
    ) {
        Column(
            modifier = Modifier
                .fillMaxSize()
                .imePadding()
                .verticalScroll(rememberScrollState())
                .padding(horizontal = 24.dp),
            horizontalAlignment = Alignment.CenterHorizontally
        ) {
            Spacer(Modifier.height(54.dp))

            // Top Brand Header (auto-adapts to system Light/Dark mode)
            AppLogoBadge(sizeDp = 76)
            Spacer(Modifier.height(14.dp))
            Text("Qlink", fontSize = 29.sp, fontWeight = FontWeight.Bold, color = TextPrimary)
            Spacer(Modifier.height(8.dp))
            Text(
                text = when {
                    resetMode -> "输入邮箱重置密码"
                    modeOtp -> "使用邮箱验证码继续"
                    isRegister -> "使用邮箱创建 Qlink 账号"
                    else -> "使用邮箱或账号密码继续"
                },
                fontSize = 14.5.sp,
                color = TextSecondary,
            )

            Spacer(Modifier.height(30.dp))

            // Single Unified Crisp White Grouped Card with Hairline Dividers (Image 6)
            Surface(
                shape = RoundedCornerShape(16.dp),
                color = CardWhite,
                shadowElevation = 2.dp,
                modifier = Modifier.fillMaxWidth()
            ) {
                Column(modifier = Modifier.fillMaxWidth()) {
                    // Row 1: Identifier input
                    Box(
                        modifier = Modifier
                            .fillMaxWidth()
                            .height(54.dp)
                            .padding(horizontal = 18.dp),
                        contentAlignment = Alignment.CenterStart
                    ) {
                        if (identifier.isEmpty()) {
                            Text(
                                text = if (modeOtp || resetMode || isRegister) "请输入邮箱地址" else "邮箱或账号",
                                fontSize = 16.sp,
                                color = Color(0xFF9CA3AF)
                            )
                        }
                        BasicTextField(
                            value = identifier,
                            onValueChange = {
                                identifier = it
                                if (totpRequired) {
                                    totpRequired = false
                                    totpCode = ""
                                }
                            },
                            singleLine = true,
                            textStyle = TextStyle(fontSize = 16.sp, color = TextPrimary),
                            cursorBrush = SolidColor(BrandBlue),
                            keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Email),
                            modifier = Modifier.fillMaxWidth()
                        )
                    }

                    HorizontalDivider(
                        color = Color(0xFFECEEF2),
                        thickness = 0.7.dp,
                        modifier = Modifier.padding(start = 18.dp)
                    )

                    if (modeOtp || resetMode) {
                        // Row 2: OTP + Hairline Vertical Divider + "获取验证码"
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .height(54.dp),
                            verticalAlignment = Alignment.CenterVertically
                        ) {
                            Box(
                                modifier = Modifier
                                    .weight(1f)
                                    .padding(horizontal = 18.dp),
                                contentAlignment = Alignment.CenterStart
                            ) {
                                if (otpCode.isEmpty()) {
                                    Text("验证码", fontSize = 16.sp, color = Color(0xFF9CA3AF))
                                }
                                BasicTextField(
                                    value = otpCode,
                                    onValueChange = { otpCode = it.filter { ch -> ch.isDigit() }.take(6) },
                                    singleLine = true,
                                    textStyle = TextStyle(fontSize = 16.sp, color = TextPrimary),
                                    cursorBrush = SolidColor(BrandBlue),
                                    keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number),
                                    modifier = Modifier.fillMaxWidth()
                                )
                            }

                            Box(
                                modifier = Modifier
                                    .width(0.7.dp)
                                    .height(22.dp)
                                    .background(Color(0xFFE5E7EB))
                            )

                            Box(
                                modifier = Modifier
                                    .width(114.dp)
                                    .fillMaxHeight()
                                    .clickable(enabled = !busy && countdown == 0) {
                                        val err = validateEmailOnly(identifier)
                                        if (err != null) {
                                            onToast(err)
                                            return@clickable
                                        }
                                        scope.launch {
                                            busy = true
                                            runCatching {
                                                HubAccountClient.sendCode(hubHttp, identifier.trim(), "email", if (resetMode) "reset" else "login")
                                            }.onSuccess { res ->
                                                countdown = 60
                                                sentHint = "验证码已发送至邮箱 ${res.maskedTarget}"
                                            }.onFailure { onToast(it.message ?: "发送失败") }
                                            busy = false
                                        }
                                    },
                                contentAlignment = Alignment.Center
                            ) {
                                Text(
                                    text = if (countdown > 0) "${countdown}s" else "获取验证码",
                                    fontSize = 15.sp,
                                    fontWeight = FontWeight.Medium,
                                    color = if (countdown > 0) TextSecondary else BrandBlue
                                )
                            }
                        }
                    }

                    if (!modeOtp || resetMode) {
                        if (resetMode) {
                            HorizontalDivider(
                                color = Color(0xFFECEEF2),
                                thickness = 0.7.dp,
                                modifier = Modifier.padding(start = 18.dp)
                            )
                        }
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .height(54.dp)
                                .padding(start = 18.dp, end = 8.dp),
                            verticalAlignment = Alignment.CenterVertically
                        ) {
                            Box(
                                modifier = Modifier.weight(1f),
                                contentAlignment = Alignment.CenterStart
                            ) {
                                if (password.isEmpty()) {
                                    Text(
                                        text = if (resetMode) "新密码（至少 8 位）" else if (isRegister) "设置密码（至少 8 位）" else "密码",
                                        fontSize = 16.sp,
                                        color = Color(0xFF9CA3AF)
                                    )
                                }
                                BasicTextField(
                                    value = password,
                                    onValueChange = { password = it },
                                    singleLine = true,
                                    textStyle = TextStyle(fontSize = 16.sp, color = TextPrimary),
                                    cursorBrush = SolidColor(BrandBlue),
                                    visualTransformation = if (showPassword) VisualTransformation.None else PasswordVisualTransformation(),
                                    modifier = Modifier.fillMaxWidth()
                                )
                            }
                            IconButton(onClick = { showPassword = !showPassword }) {
                                if (showPassword) {
                                    QlinkIconEyeOff(tint = TextSecondary, size = 19.dp)
                                } else {
                                    QlinkIconEye(tint = TextSecondary, size = 19.dp)
                                }
                            }
                        }
                    }

                    if (totpRequired) {
                        HorizontalDivider(
                            color = Color(0xFFECEEF2),
                            thickness = 0.7.dp,
                            modifier = Modifier.padding(start = 18.dp)
                        )
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .height(54.dp)
                                .padding(horizontal = 18.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(8.dp),
                        ) {
                            QlinkIconShieldCheck(
                                tint = BrandBlue,
                                size = 18.dp,
                            )
                            Box(
                                modifier = Modifier.weight(1f),
                                contentAlignment = Alignment.CenterStart,
                            ) {
                                if (totpCode.isEmpty()) {
                                    Text(
                                        "6 位动态码或 8 位恢复码",
                                        fontSize = 15.5.sp,
                                        color = Color(0xFF9CA3AF),
                                    )
                                }
                                BasicTextField(
                                    value = totpCode,
                                    onValueChange = { raw ->
                                        totpCode = raw
                                            .uppercase()
                                            .filter { it.isLetterOrDigit() || it == '-' }
                                            .take(12)
                                    },
                                    singleLine = true,
                                    textStyle = TextStyle(
                                        fontSize = 16.sp,
                                        color = TextPrimary,
                                        fontFamily = FontFamily.Monospace,
                                    ),
                                    cursorBrush = SolidColor(BrandBlue),
                                    modifier = Modifier.fillMaxWidth(),
                                )
                            }
                        }
                    }
                }
            }

            AnimatedVisibility(visible = totpRequired) {
                Text(
                    text = "该账号已开启两步验证，请输入验证器中的 6 位动态码或备用恢复码（XXXX-XXXX）",
                    fontSize = 12.sp,
                    color = BrandBlue,
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(top = 10.dp, start = 4.dp)
                )
            }

            AnimatedVisibility(visible = sentHint != null) {
                Text(
                    text = sentHint.orEmpty(),
                    fontSize = 12.sp,
                    color = Color(0xFF15803D),
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(top = 10.dp, start = 4.dp)
                )
            }

            Spacer(Modifier.height(22.dp))

            // Primary Full-Width Apple Blue Pill Button
            Surface(
                onClick = {
                    if (busy) return@Surface
                    if (!agreed && !resetMode) {
                        onToast("请先同意用户协议与隐私政策")
                        return@Surface
                    }
                    val trimmedId = identifier.trim()
                    if (resetMode || modeOtp || isRegister) {
                        val err = validateEmailOnly(trimmedId)
                        if (err != null) {
                            onToast(err)
                            return@Surface
                        }
                    } else if (trimmedId.isBlank()) {
                        onToast("请输入邮箱或账号")
                        return@Surface
                    }
                    val cleanTotp = totpCode.trim().takeIf { it.isNotEmpty() }
                    if (totpRequired && cleanTotp == null) {
                        onToast("请输入 6 位动态验证码或恢复码")
                        return@Surface
                    }
                    scope.launch {
                        busy = true
                        val result = runCatching {
                            when {
                                resetMode -> {
                                    if (otpCode.length != 6) throw RuntimeException("请输入 6 位验证码")
                                    if (password.length < 8) throw RuntimeException("密码至少 8 位")
                                    HubAccountClient.resetPassword(hubHttp, trimmedId, otpCode, password, cleanTotp)
                                }
                                modeOtp -> {
                                    if (otpCode.length != 6) throw RuntimeException("请输入 6 位验证码")
                                    HubAccountClient.loginCode(hubHttp, trimmedId, otpCode, "email", cleanTotp)
                                }
                                isRegister -> {
                                    if (password.length < 8) throw RuntimeException("密码至少 8 位")
                                    HubAccountClient.register(hubHttp, trimmedId, password, null)
                                }
                                else -> {
                                    HubAccountClient.login(hubHttp, trimmedId, password, cleanTotp)
                                }
                            }
                        }
                        result.onSuccess { (tok, usr) -> onLoggedIn(tok, usr) }
                            .onFailure { err ->
                                val msg = err.message.orEmpty()
                                val needsTotp = msg.contains("TOTP_REQUIRED", ignoreCase = true) ||
                                    msg.contains("动态验证码") ||
                                    msg.contains("2FA", ignoreCase = true) ||
                                    msg.contains("两步验证")
                                if (needsTotp) {
                                    totpRequired = true
                                    val cleanMsg = msg.replace(Regex("^TOTP_REQUIRED:\\s*", RegexOption.IGNORE_CASE), "").trim()
                                    onToast(cleanMsg.ifBlank { "请输入 6 位动态验证码或恢复码" })
                                } else {
                                    onToast(msg.ifBlank { "操作失败" })
                                }
                            }
                        busy = false
                    }
                },
                shape = CircleShape,
                color = if (busy) BrandBlue.copy(alpha = 0.6f) else BrandBlue,
                shadowElevation = 2.dp,
                modifier = Modifier.fillMaxWidth().height(50.dp)
            ) {
                Box(contentAlignment = Alignment.Center) {
                    if (busy) {
                        CircularProgressIndicator(modifier = Modifier.size(20.dp), color = Color.White, strokeWidth = 2.dp)
                    } else {
                        Text(
                            when {
                                resetMode -> "确认重置"
                                modeOtp -> "登录"
                                isRegister -> "注册并登录"
                                else -> "登录"
                            },
                            color = Color.White,
                            fontSize = 16.5.sp,
                            fontWeight = FontWeight.SemiBold,
                            maxLines = 1,
                        )
                    }
                }
            }

            Spacer(Modifier.height(20.dp))

            // Centered Mode Toggle Link (Exact Image 6: "使用密码登录")
            if (resetMode) {
                Text(
                    text = "返回登录",
                    fontSize = 15.sp,
                    fontWeight = FontWeight.Medium,
                    color = BrandBlue,
                    modifier = Modifier
                        .clip(RoundedCornerShape(8.dp))
                        .clickable { resetMode = false; sentHint = null; totpRequired = false; totpCode = "" }
                        .padding(horizontal = 12.dp, vertical = 6.dp)
                )
            } else {
                Text(
                    text = if (modeOtp) "使用密码登录" else "使用验证码登录",
                    fontSize = 15.sp,
                    fontWeight = FontWeight.Medium,
                    color = BrandBlue,
                    modifier = Modifier
                        .clip(RoundedCornerShape(8.dp))
                        .clickable {
                            modeOtp = !modeOtp
                            isRegister = false
                            sentHint = null
                            totpRequired = false
                            totpCode = ""
                        }
                        .padding(horizontal = 12.dp, vertical = 6.dp)
                )

                if (!modeOtp) {
                    Spacer(Modifier.height(10.dp))
                    Row(
                        horizontalArrangement = Arrangement.spacedBy(16.dp),
                        verticalAlignment = Alignment.CenterVertically
                    ) {
                        Text(
                            "忘记密码",
                            fontSize = 13.sp,
                            color = TextSecondary,
                            modifier = Modifier
                                .clip(RoundedCornerShape(6.dp))
                                .clickable { resetMode = true; sentHint = null; totpRequired = false; totpCode = "" }
                                .padding(horizontal = 6.dp, vertical = 4.dp)
                        )
                        Text("·", color = TextSecondary.copy(alpha = 0.5f))
                        Text(
                            if (isRegister) "已有账号" else "创建账号",
                            fontSize = 13.sp,
                            fontWeight = FontWeight.Medium,
                            color = BrandBlue,
                            modifier = Modifier
                                .clip(RoundedCornerShape(6.dp))
                                .clickable { isRegister = !isRegister; totpRequired = false; totpCode = "" }
                                .padding(horizontal = 6.dp, vertical = 4.dp)
                        )
                    }
                }
            }

            Spacer(Modifier.height(92.dp))
        }

        // Bottom Anchored Agreement Bar (stays anchored at bottom, never floats up over login button with IME!)
        if (!resetMode && imeBottomPx == 0) {
            var activeLegalDoc by remember { mutableStateOf<String?>(null) }
            Row(
                modifier = Modifier
                    .align(Alignment.BottomCenter)
                    .padding(bottom = 22.dp)
                    .padding(horizontal = 12.dp, vertical = 8.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(4.dp)
            ) {
                Row(
                    modifier = Modifier.clickable(
                        interactionSource = remember { MutableInteractionSource() },
                        indication = null
                    ) { agreed = !agreed },
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    QlinkSmoothCheckbox(checked = agreed, size = 18.dp)
                    Text("同意", fontSize = 13.sp, color = TextSecondary, maxLines = 1, softWrap = false)
                }
                Text(
                    "《用户协议》",
                    fontSize = 13.sp,
                    color = BrandBlue,
                    maxLines = 1,
                    softWrap = false,
                    modifier = Modifier.clickable { activeLegalDoc = "terms" },
                )
                Text("与", fontSize = 13.sp, color = TextSecondary, maxLines = 1, softWrap = false)
                Text(
                    "《隐私政策》",
                    fontSize = 13.sp,
                    color = BrandBlue,
                    maxLines = 1,
                    softWrap = false,
                    modifier = Modifier.clickable { activeLegalDoc = "privacy" },
                )
            }
            activeLegalDoc?.let { kind ->
                LegalDocumentDialog(
                    kind = kind,
                    onSwitch = { activeLegalDoc = if (kind == "terms") "privacy" else "terms" },
                    onDismiss = { activeLegalDoc = null },
                    onAgree = {
                        agreed = true
                        activeLegalDoc = null
                    },
                )
            }
        }
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun ControllableDevicesTab(
    devices: List<AccountDevice>,
    localDeviceId: String,
    hasLoadedOnce: Boolean,
    refreshing: Boolean,
    nudgingDeviceId: String? = null,
    coldStartResumeSession: LastActiveSession? = null,
    onResumeColdStartSession: (LastActiveSession) -> Unit = {},
    onDismissColdStartSession: () -> Unit = {},
    onRefresh: () -> Unit,
    onSelectDevice: (AccountDevice) -> Unit,
    onNudge: ((AccountDevice) -> Unit)? = null,
    onRemoveDevice: (AccountDevice) -> Unit = {},
    onScanQr: () -> Unit,
) {
    var onlineExpanded by remember { mutableStateOf(true) }
    var offlineExpanded by remember { mutableStateOf(false) }
    var showAllIncludingSelf by remember { mutableStateOf(false) }
    var pendingRemoveDevice by remember { mutableStateOf<AccountDevice?>(null) }

    val filtered = remember(devices, showAllIncludingSelf, localDeviceId) {
        if (showAllIncludingSelf) devices else devices.filter { it.deviceId != localDeviceId }
    }
    val onlineList = remember(filtered, localDeviceId) { filtered.filter { it.online || it.deviceId == localDeviceId } }
    val offlineList = remember(filtered, localDeviceId) { filtered.filter { !it.online && it.deviceId != localDeviceId } }

    Column(modifier = Modifier.fillMaxSize().padding(horizontal = 18.dp)) {
        // Header Row matching iOS Apple Glass aesthetics (no crowding on narrow screens)
        Row(
            modifier = Modifier.fillMaxWidth().padding(top = 12.dp, bottom = 14.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp)
        ) {
            Text(
                "可控设备",
                fontSize = 26.sp,
                fontWeight = FontWeight.Bold,
                color = TextPrimary,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                modifier = Modifier.weight(1f, fill = false),
            )
            Spacer(Modifier.weight(1f))
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalAlignment = Alignment.CenterVertically) {
                Surface(
                    onClick = { showAllIncludingSelf = !showAllIncludingSelf },
                    shape = CircleShape,
                    color = CardWhite,
                    shadowElevation = 2.dp,
                    border = BorderStroke(0.8.dp, Color(0xFFE5E9F2)),
                    modifier = Modifier.height(38.dp),
                ) {
                    Row(
                        modifier = Modifier.padding(horizontal = 12.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        QlinkTabDevicesIcon(tint = TextPrimary, size = 15.dp)
                        Spacer(Modifier.width(5.dp))
                        Text(
                            if (showAllIncludingSelf) "仅远端" else "全部设备",
                            fontSize = 12.5.sp,
                            fontWeight = FontWeight.SemiBold,
                            color = TextPrimary,
                            maxLines = 1,
                            softWrap = false,
                        )
                    }
                }
                Surface(
                    onClick = onScanQr,
                    shape = CircleShape,
                    color = CardWhite,
                    shadowElevation = 2.dp,
                    border = BorderStroke(0.8.dp, Color(0xFFE5E9F2)),
                    modifier = Modifier.size(38.dp)
                ) {
                    Box(contentAlignment = Alignment.Center) {
                        QlinkScanQrIcon(tint = TextPrimary, size = 17.dp)
                    }
                }
            }
        }

        AnimatedVisibility(
            visible = coldStartResumeSession != null,
            enter = fadeIn(tween(180)) + expandVertically(tween(200)),
            exit = fadeOut(tween(150)) + shrinkVertically(tween(180)),
        ) {
            coldStartResumeSession?.let { sess ->
                Surface(
                    onClick = { onResumeColdStartSession(sess) },
                    shape = CircleShape,
                    color = BrandBlueSoft,
                    border = BorderStroke(0.9.dp, BrandBlue.copy(alpha = 0.24f)),
                    shadowElevation = 2.dp,
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(bottom = 12.dp),
                ) {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(start = 12.dp, end = 8.dp, top = 8.dp, bottom = 8.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(9.dp),
                    ) {
                        Box(
                            modifier = Modifier
                                .size(26.dp)
                                .clip(CircleShape)
                                .background(BrandBlue),
                            contentAlignment = Alignment.Center,
                        ) {
                            Icon(
                                imageVector = Icons.Rounded.PlayArrow,
                                contentDescription = null,
                                tint = Color.White,
                                modifier = Modifier.size(16.dp),
                            )
                        }
                        Text(
                            text = "继续连接 ${sess.deviceName}",
                            fontSize = 13.5.sp,
                            fontWeight = FontWeight.SemiBold,
                            color = BrandBlue,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                            modifier = Modifier.weight(1f),
                        )
                        Box(
                            modifier = Modifier
                                .size(28.dp)
                                .clip(CircleShape)
                                .clickable { onDismissColdStartSession() },
                            contentAlignment = Alignment.Center,
                        ) {
                            QlinkIconClose(tint = BrandBlue.copy(alpha = 0.72f), size = 13.dp)
                        }
                    }
                }
            }
        }

        LazyColumn(
            modifier = Modifier.fillMaxSize(),
            verticalArrangement = Arrangement.spacedBy(12.dp),
            contentPadding = PaddingValues(bottom = 16.dp)
        ) {
            if (!hasLoadedOnce && filtered.isEmpty()) {
                items(2) { DeviceSkeletonCard() }
            } else if (filtered.isEmpty() && !refreshing) {
                item {
                    Card(
                        shape = RoundedCornerShape(20.dp),
                        colors = CardDefaults.cardColors(containerColor = CardWhite),
                        modifier = Modifier.fillMaxWidth().padding(top = 16.dp)
                    ) {
                        Column(
                            modifier = Modifier.fillMaxWidth().padding(28.dp),
                            horizontalAlignment = Alignment.CenterHorizontally,
                            verticalArrangement = Arrangement.spacedBy(10.dp)
                        ) {
                            QlinkIconDesktopDevice(tint = BrandBlue, size = 40.dp)
                            Text("暂无设备", fontSize = 15.sp, fontWeight = FontWeight.SemiBold, color = TextPrimary)
                            AppleCapsuleButton(
                                text = "扫码登录电脑",
                                onClick = onScanQr,
                                containerColor = BrandBlue,
                                height = 44.dp,
                                horizontalPadding = 20.dp,
                                leadingIcon = {
                                    QlinkScanQrIcon(tint = Color.White, size = 17.dp)
                                },
                            )
                        }
                    }
                }
            } else {
                // Online Section
                item {
                    SectionToggleHeader("在线设备 ${onlineList.size}", onlineExpanded) { onlineExpanded = !onlineExpanded }
                }
                if (onlineExpanded) {
                    items(onlineList, key = { it.deviceId }) { dev ->
                        SwipeableDeviceRow(
                            device = dev,
                            isSelf = dev.deviceId == localDeviceId,
                            localDeviceId = localDeviceId,
                            isNudging = nudgingDeviceId == dev.deviceId,
                            isPendingRemove = pendingRemoveDevice?.deviceId == dev.deviceId,
                            onNudge = onNudge?.let { fn -> { fn(dev) } },
                            onClick = { onSelectDevice(dev) },
                            onRequestRemove = { pendingRemoveDevice = dev },
                        )
                    }
                }

                // Offline Section
                if (offlineList.isNotEmpty()) {
                    item {
                        Spacer(Modifier.height(4.dp))
                        SectionToggleHeader("离线设备 ${offlineList.size}", offlineExpanded) { offlineExpanded = !offlineExpanded }
                    }
                    if (offlineExpanded) {
                        items(offlineList, key = { it.deviceId }) { dev ->
                            SwipeableDeviceRow(
                                device = dev,
                                isSelf = dev.deviceId == localDeviceId,
                                localDeviceId = localDeviceId,
                                isPendingRemove = pendingRemoveDevice?.deviceId == dev.deviceId,
                                onClick = { onSelectDevice(dev) },
                                onRequestRemove = { pendingRemoveDevice = dev },
                            )
                        }
                    }
                }
            }
        }
    }

    pendingRemoveDevice?.let { targetDev ->
        AlertDialog(
            onDismissRequest = { pendingRemoveDevice = null },
            title = { Text("确认移除设备") },
            text = { Text("确定要从账号中移除「${targetDev.label}」吗？移除后需重新登录绑定才可再次控制。") },
            confirmButton = {
                TextButton(
                    onClick = {
                        pendingRemoveDevice = null
                        onRemoveDevice(targetDev)
                    }
                ) {
                    Text("确认移除", color = Color(0xFFFF3B30), fontWeight = FontWeight.SemiBold)
                }
            },
            dismissButton = {
                TextButton(onClick = { pendingRemoveDevice = null }) {
                    Text("取消")
                }
            },
        )
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun SwipeableDeviceRow(
    device: AccountDevice,
    isSelf: Boolean,
    localDeviceId: String,
    isNudging: Boolean = false,
    isPendingRemove: Boolean = false,
    onNudge: (() -> Unit)? = null,
    onClick: () -> Unit,
    onRequestRemove: () -> Unit,
) {
    if (isSelf) {
        DeviceWallpaperCard(
            device = device,
            isSelf = true,
            localDeviceId = localDeviceId,
            isNudging = isNudging,
            onNudge = onNudge,
            onClick = onClick,
        )
        return
    }
    val dismissState = rememberSwipeToDismissBoxState(
        confirmValueChange = { value ->
            if (value == SwipeToDismissBoxValue.EndToStart) {
                onRequestRemove()
                true
            } else {
                false
            }
        }
    )
    LaunchedEffect(isPendingRemove, dismissState.currentValue) {
        if (!isPendingRemove && dismissState.currentValue != SwipeToDismissBoxValue.Settled) {
            dismissState.reset()
        }
    }
    SwipeToDismissBox(
        state = dismissState,
        enableDismissFromStartToEnd = false,
        enableDismissFromEndToStart = true,
        modifier = Modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(16.dp)),
        backgroundContent = {
            Box(
                modifier = Modifier
                    .fillMaxSize()
                    .clip(RoundedCornerShape(16.dp))
                    .background(Color(0xFFFF3B30))
                    .padding(horizontal = 22.dp),
                contentAlignment = Alignment.CenterEnd,
            ) {
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    QlinkIconTrash(tint = Color.White, size = 18.dp)
                    Text(
                        "删除",
                        color = Color.White,
                        fontSize = 13.5.sp,
                        fontWeight = FontWeight.SemiBold,
                    )
                }
            }
        },
        content = {
            DeviceWallpaperCard(
                device = device,
                isSelf = false,
                localDeviceId = localDeviceId,
                isNudging = isNudging,
                onNudge = onNudge,
                onClick = onClick,
            )
        },
    )
}

@Composable
private fun SectionToggleHeader(title: String, expanded: Boolean, onToggle: () -> Unit) {
    val isOffline = title.startsWith("离线")
    val rot by animateFloatAsState(
        targetValue = if (expanded) 90f else 0f,
        animationSpec = spring(stiffness = Spring.StiffnessMediumLow),
        label = "chevron"
    )
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .heightIn(min = 46.dp)
            .clip(RoundedCornerShape(12.dp))
            .clickable { onToggle() }
            .padding(horizontal = 6.dp, vertical = 8.dp),
        verticalAlignment = Alignment.CenterVertically
    ) {
        Box(
            modifier = Modifier
                .size(7.dp)
                .clip(CircleShape)
                .background(if (isOffline) Color(0xFFA2ABB8) else Color(0xFF2EC66B))
        )
        Spacer(Modifier.width(8.dp))
        Text(
            title,
            fontSize = 14.sp,
            color = if (isOffline) TextSecondary else TextPrimary,
            fontWeight = FontWeight.SemiBold,
            modifier = Modifier.weight(1f)
        )
        Row(
            modifier = Modifier
                .clip(CircleShape)
                .background(Color(0x0D000000))
                .padding(horizontal = 10.dp, vertical = 4.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(3.dp)
        ) {
            Text(
                if (expanded) "收起" else "展开",
                fontSize = 11.5.sp,
                color = TextSecondary,
                fontWeight = FontWeight.Medium
            )
            Icon(
                Icons.AutoMirrored.Rounded.KeyboardArrowRight,
                contentDescription = null,
                tint = TextSecondary,
                modifier = Modifier.size(16.dp).rotate(rot)
            )
        }
    }
}

@Composable
private fun DeviceWallpaperCard(
    device: AccountDevice,
    isSelf: Boolean,
    localDeviceId: String = "",
    isNudging: Boolean = false,
    onNudge: (() -> Unit)? = null,
    onClick: () -> Unit,
) {
    val isPc = device.osName.lowercase().contains("win") || device.osName.lowercase().contains("mac") || device.osName.lowercase().contains("linux")
    val effectiveOnline = device.online || isSelf
    val busyByOther = !isSelf && device.isControlledByOther(localDeviceId)
    val interactionSource = remember { MutableInteractionSource() }
    val pressed by interactionSource.collectIsPressedAsState()
    val cardScale by animateFloatAsState(
        targetValue = if (pressed) 0.975f else 1f,
        animationSpec = spring(stiffness = Spring.StiffnessMedium),
        label = "card_scale"
    )
    Surface(
        shape = RoundedCornerShape(16.dp),
        color = CardWhite,
        shadowElevation = 1.dp,
        modifier = Modifier
            .fillMaxWidth()
            .height(90.dp)
            .scale(cardScale)
            .clickable(interactionSource = interactionSource, indication = null) { onClick() }
    ) {
        Row(modifier = Modifier.fillMaxSize(), verticalAlignment = Alignment.CenterVertically) {
            // Left Wallpaper Thumbnail matching UU mobile card
            Box(
                modifier = Modifier
                    .width(136.dp)
                    .fillMaxHeight()
                    .clip(RoundedCornerShape(topStart = 16.dp, bottomStart = 16.dp))
            ) {
                DeviceRealWallpaper(
                    wallpaperB64 = device.wallpaperB64,
                    isPc = isPc,
                    online = effectiveOnline,
                    modifier = Modifier.fillMaxSize()
                )
                if (busyByOther) {
                    Row(
                        modifier = Modifier
                            .padding(8.dp)
                            .clip(CircleShape)
                            .background(Color(0xC2141008))
                            .padding(horizontal = 8.dp, vertical = 3.dp),
                        verticalAlignment = Alignment.CenterVertically
                    ) {
                        Box(Modifier.size(6.dp).clip(CircleShape).background(Color(0xFFFF9F0A)))
                        Spacer(Modifier.width(5.dp))
                        Text("被控中", color = Color.White, fontSize = 11.sp, fontWeight = FontWeight.SemiBold)
                    }
                } else if (effectiveOnline) {
                    Row(
                        modifier = Modifier
                            .padding(8.dp)
                            .clip(RoundedCornerShape(999.dp))
                            .background(Color(0xB30D131F))
                            .padding(horizontal = 8.dp, vertical = 3.dp),
                        verticalAlignment = Alignment.CenterVertically
                    ) {
                        Box(Modifier.size(6.dp).clip(CircleShape).background(OnlineGreen))
                        Spacer(Modifier.width(5.dp))
                        Text("在线", color = Color.White, fontSize = 11.sp, fontWeight = FontWeight.Medium)
                    }
                }
            }

            // Right Info Area
            Row(
                modifier = Modifier.weight(1f).padding(horizontal = 14.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp)
            ) {
                Column(modifier = Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(6.dp)) {
                    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                        Text(
                            device.label,
                            fontSize = 16.sp,
                            fontWeight = FontWeight.SemiBold,
                            color = if (effectiveOnline) TextPrimary else TextSecondary,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                            modifier = Modifier.weight(1f, fill = false),
                        )
                        if (isSelf) {
                            Text(
                                "本机",
                                fontSize = 10.sp,
                                color = BrandBlue,
                                modifier = Modifier
                                    .clip(RoundedCornerShape(5.dp))
                                    .background(BrandBlueSoft)
                                    .padding(horizontal = 5.dp, vertical = 1.dp)
                            )
                        }
                    }
                    if (busyByOther) {
                        Text(
                            "正被 ${device.controllerLabel} 控制",
                            fontSize = 11.5.sp,
                            fontWeight = FontWeight.Medium,
                            color = Color(0xFFD97706),
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    } else {
                        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                            Box(
                                modifier = Modifier
                                    .size(22.dp)
                                    .clip(RoundedCornerShape(6.dp))
                                    .background(if (effectiveOnline) BrandBlue else Color(0xFFB5BDCB)),
                                contentAlignment = Alignment.Center
                            ) {
                                if (isPc) {
                                    QlinkIconDesktopDevice(tint = Color.White, size = 14.dp)
                                } else {
                                    QlinkIconMobileDevice(tint = Color.White, size = 14.dp)
                                }
                            }
                            if (device.shortId.isNotBlank()) {
                                Text(device.formattedShortId, fontSize = 12.sp, color = TextSecondary, fontFamily = FontFamily.Monospace, maxLines = 1)
                            }
                        }
                    }
                }
                if (busyByOther && onNudge != null) {
                    Surface(
                        onClick = { if (!isNudging) onNudge() },
                        shape = CircleShape,
                        color = Color(0xFFFF9F0A).copy(alpha = if (isNudging) 0.55f else 0.94f),
                    ) {
                        Row(
                            modifier = Modifier.padding(horizontal = 10.dp, vertical = 6.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(3.dp),
                        ) {
                            Icon(Icons.Rounded.NotificationsActive, contentDescription = "提醒对方", tint = Color.White, modifier = Modifier.size(12.dp))
                            Text(if (isNudging) "已提醒" else "提醒", color = Color.White, fontSize = 11.5.sp, fontWeight = FontWeight.SemiBold, maxLines = 1, softWrap = false)
                        }
                    }
                } else {
                    Icon(Icons.AutoMirrored.Rounded.KeyboardArrowRight, contentDescription = null, tint = Color(0xFFB4BAC6))
                }
            }
        }
    }
}

/**
 * Crisp procedural wallpaper matching Windows 11 blue silk bloom (for PCs) and sleek phone card (for mobile devices).
 */
@Composable
private fun DeviceArtWallpaper(isPc: Boolean, online: Boolean, modifier: Modifier = Modifier) {
    Canvas(modifier = modifier) {
        if (isPc) {
            drawRect(
                brush = Brush.linearGradient(
                    colors = if (online) listOf(Color(0xFF041028), Color(0xFF0A245E), Color(0xFF030B1C))
                    else listOf(Color(0xFF1F2736), Color(0xFF2D3748), Color(0xFF1A202C))
                )
            )
            // Layered Windows 11-inspired glass bloom petals
            val cx = size.width * 0.52f
            val cy = size.height * 0.52f
            val r = minOf(size.width, size.height) * 0.48f
            drawCircle(
                brush = Brush.radialGradient(
                    colors = listOf(if (online) Color(0xFF3FA6FF) else Color(0xFF6B7A94), Color.Transparent),
                    center = Offset(cx - r * 0.25f, cy - r * 0.15f),
                    radius = r * 1.15f
                ),
                radius = r * 1.15f,
                center = Offset(cx - r * 0.25f, cy - r * 0.15f)
            )
            drawCircle(
                brush = Brush.radialGradient(
                    colors = listOf(if (online) Color(0xFF1C5CFF) else Color(0xFF4A5568), Color.Transparent),
                    center = Offset(cx + r * 0.25f, cy + r * 0.18f),
                    radius = r * 1.05f
                ),
                radius = r * 1.05f,
                center = Offset(cx + r * 0.25f, cy + r * 0.18f)
            )
            drawCircle(
                brush = Brush.radialGradient(
                    colors = listOf(if (online) Color(0xCC70D3FF) else Color(0x8894A3B8), Color.Transparent),
                    center = Offset(cx, cy - r * 0.08f),
                    radius = r * 0.72f
                ),
                radius = r * 0.72f,
                center = Offset(cx, cy - r * 0.08f)
            )
        } else {
            drawRect(
                brush = Brush.linearGradient(listOf(Color(0xFFD5E6FB), Color(0xFFBDD8FA)))
            )
            val pw = size.width * 0.34f
            val ph = size.height * 0.84f
            val left = (size.width - pw) / 2f
            val top = (size.height - ph) / 2f
            drawRoundRect(
                brush = Brush.linearGradient(listOf(Color(0xFF67A8FF), Color(0xFF2B6DF5))),
                topLeft = Offset(left, top),
                size = Size(pw, ph),
                cornerRadius = CornerRadius(14f, 14f)
            )
            drawRoundRect(
                color = Color(0x66FFFFFF),
                topLeft = Offset(left + 6f, top + 6f),
                size = Size(pw - 12f, ph * 0.38f),
                cornerRadius = CornerRadius(10f, 10f)
            )
        }
    }
}

private object WallpaperBitmapCache {
    private val cache = LruCache<String, ImageBitmap>(16)

    fun decode(raw: String): ImageBitmap? {
        if (raw.isBlank()) return null
        val key = "${raw.take(48)}_${raw.length}"
        cache.get(key)?.let { return it }
        val b64 = raw.substringAfter(",", raw)
        return runCatching {
            val bytes = Base64.decode(b64, Base64.DEFAULT)
            BitmapFactory.decodeByteArray(bytes, 0, bytes.size)?.asImageBitmap()?.also {
                cache.put(key, it)
            }
        }.getOrNull()
    }
}

@Composable
private fun DeviceRealWallpaper(
    wallpaperB64: String,
    isPc: Boolean,
    online: Boolean,
    modifier: Modifier = Modifier,
) {
    val bmp = remember(wallpaperB64) { WallpaperBitmapCache.decode(wallpaperB64) }
    if (bmp != null) {
        Box(modifier = modifier) {
            Image(
                bitmap = bmp,
                contentDescription = null,
                contentScale = ContentScale.Crop,
                modifier = Modifier.fillMaxSize()
            )
            Box(
                modifier = Modifier
                    .fillMaxSize()
                    .background(
                        Brush.verticalGradient(
                            if (online) listOf(Color(0x14000000), Color(0x4A000000))
                            else listOf(Color(0x66111622), Color(0x88111622))
                        )
                    )
            )
        }
    } else {
        DeviceArtWallpaper(isPc = isPc, online = online, modifier = modifier)
    }
}

@Composable
private fun DeviceSkeletonCard() {
    val inf = rememberInfiniteTransition(label = "skel")
    val alpha by inf.animateFloat(
        initialValue = 0.45f,
        targetValue = 0.92f,
        animationSpec = infiniteRepeatable(tween(820, easing = FastOutSlowInEasing), RepeatMode.Reverse),
        label = "skel_alpha"
    )
    Surface(
        shape = RoundedCornerShape(16.dp),
        color = CardWhite,
        shadowElevation = 1.dp,
        modifier = Modifier.fillMaxWidth().height(90.dp)
    ) {
        Row(modifier = Modifier.fillMaxSize(), verticalAlignment = Alignment.CenterVertically) {
            Box(
                modifier = Modifier
                    .width(136.dp)
                    .fillMaxHeight()
                    .background(Color(0xFFE5E9F0).copy(alpha = alpha))
            )
            Column(
                modifier = Modifier.padding(horizontal = 14.dp),
                verticalArrangement = Arrangement.spacedBy(10.dp)
            ) {
                Box(
                    modifier = Modifier
                        .width(116.dp)
                        .height(14.dp)
                        .clip(RoundedCornerShape(6.dp))
                        .background(Color(0xFFE5E9F0).copy(alpha = alpha))
                )
                Box(
                    modifier = Modifier
                        .width(84.dp)
                        .height(10.dp)
                        .clip(RoundedCornerShape(5.dp))
                        .background(Color(0xFFEEF1F6).copy(alpha = alpha))
                )
            }
        }
    }
}

@Composable
private fun DeviceDetailScreen(
    device: AccountDevice,
    isSelf: Boolean,
    localDeviceId: String = "",
    isNudging: Boolean = false,
    onNudge: (() -> Unit)? = null,
    onTakeover: (() -> Unit)? = null,
    onBack: () -> Unit,
    onEnterDesktop: (viewOnly: Boolean, muteOverride: Boolean?, relayOverride: Boolean?, launchAppTarget: String?) -> Unit,
    onToggleFavorite: () -> Unit,
    onRename: (String) -> Unit,
    onRemove: () -> Unit,
    onQuickAction: (String) -> Unit,
) {
    val isPc = device.osName.lowercase().contains("win") || device.osName.lowercase().contains("mac") || device.osName.lowercase().contains("linux")
    val effectiveOnline = device.online || isSelf
    val busyByOther = !isSelf && device.isControlledByOther(localDeviceId)
    val clipboard = LocalClipboardManager.current
    val detailCtx = LocalContext.current
    var showMoreDialog by remember { mutableStateOf(false) }
    var aliasDraft by remember(device.deviceId, device.alias) { mutableStateOf(device.label) }
    val localFallbackHw = remember(isSelf, detailCtx) {
        if (isSelf) collectLocalAndroidHardware(detailCtx) else null
    }
    val hw = remember(device.hardware, localFallbackHw) {
        val srv = device.hardware
        if (localFallbackHw == null) {
            srv
        } else {
            DeviceHardware(
                cpu = srv?.cpu?.ifBlank { null } ?: localFallbackHw.cpu,
                gpu = srv?.gpu?.ifBlank { null } ?: localFallbackHw.gpu,
                ramGb = srv?.ramGb?.takeIf { it > 0 } ?: localFallbackHw.ramGb,
                osVersion = srv?.osVersion?.ifBlank { null } ?: localFallbackHw.osVersion,
                screen = srv?.screen?.ifBlank { null } ?: localFallbackHw.screen,
                lanIp = srv?.lanIp?.ifBlank { null } ?: localFallbackHw.lanIp,
            )
        }
    }

    Column(
        modifier = Modifier
            .fillMaxSize()
            .background(BgCanvas)
            .statusBarsPadding()
            .navigationBarsPadding()
            .verticalScroll(rememberScrollState())
            .padding(horizontal = 18.dp, vertical = 12.dp),
        verticalArrangement = Arrangement.spacedBy(16.dp)
    ) {
        // Top Navigation Bar (Apple circular Liquid Glass buttons, zero overlap on long names)
        Row(
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp),
            modifier = Modifier.fillMaxWidth()
        ) {
            Surface(
                onClick = onBack,
                shape = CircleShape,
                color = CardWhite,
                shadowElevation = 2.dp,
                border = BorderStroke(0.8.dp, Color(0xFFE5E9F2)),
                modifier = Modifier.size(40.dp)
            ) {
                Box(contentAlignment = Alignment.Center) {
                    Icon(Icons.AutoMirrored.Rounded.ArrowBack, contentDescription = "返回", tint = TextPrimary, modifier = Modifier.size(20.dp))
                }
            }
            Row(
                modifier = Modifier
                    .clip(CircleShape)
                    .background(
                        when {
                            busyByOther -> Color(0xFF33210D)
                            effectiveOnline -> Color(0xFF1A1F2B)
                            else -> Color(0xFFD5DAE5)
                        }
                    )
                    .padding(horizontal = 10.dp, vertical = 5.dp),
                verticalAlignment = Alignment.CenterVertically
            ) {
                Box(
                    Modifier.size(7.dp).clip(CircleShape).background(
                        when {
                            busyByOther -> Color(0xFFFF9F0A)
                            effectiveOnline -> OnlineGreen
                            else -> Color(0xFF8892A4)
                        }
                    )
                )
                Spacer(Modifier.width(5.dp))
                Text(
                    when {
                        busyByOther -> "被控中"
                        effectiveOnline -> "在线"
                        else -> "离线"
                    },
                    color = if (effectiveOnline || busyByOther) Color.White else TextSecondary,
                    fontSize = 12.sp,
                    fontWeight = FontWeight.Medium,
                    maxLines = 1,
                    softWrap = false,
                )
            }
            Text(
                device.label,
                fontSize = 19.sp,
                fontWeight = FontWeight.Bold,
                color = TextPrimary,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                modifier = Modifier.weight(1f, fill = false),
            )
            // Keep Android 3-dots entry next to device name (Item 6 move is iOS-only), upgraded to Apple glass circle
            Surface(
                onClick = { aliasDraft = device.label; showMoreDialog = true },
                shape = CircleShape,
                color = CardWhite,
                shadowElevation = 1.dp,
                border = BorderStroke(0.8.dp, Color(0xFFE5E9F2)),
                modifier = Modifier.size(34.dp),
            ) {
                Box(contentAlignment = Alignment.Center) {
                    Icon(
                        Icons.Rounded.MoreHoriz,
                        contentDescription = "设备信息",
                        tint = TextSecondary,
                        modifier = Modifier.size(18.dp),
                    )
                }
            }
            Spacer(Modifier.weight(1f))
            Surface(
                onClick = onToggleFavorite,
                shape = CircleShape,
                color = CardWhite,
                shadowElevation = 2.dp,
                border = BorderStroke(0.8.dp, Color(0xFFE5E9F2)),
                modifier = Modifier.size(40.dp),
            ) {
                Box(contentAlignment = Alignment.Center) {
                    Icon(
                        if (device.isFavorite) Icons.Rounded.Star else Icons.Rounded.StarBorder,
                        contentDescription = "收藏",
                        tint = if (device.isFavorite) Color(0xFFF59E0B) else TextSecondary,
                        modifier = Modifier.size(20.dp),
                    )
                }
            }
        }

        // Hero Real-Wallpaper Card + Working 4-Action Strip (PC only for remote desktop CTA & strip)
        Card(
            shape = RoundedCornerShape(20.dp),
            colors = CardDefaults.cardColors(containerColor = CardWhite),
            elevation = CardDefaults.cardElevation(defaultElevation = 2.dp),
            modifier = Modifier.fillMaxWidth()
        ) {
            Column {
                Box(
                    modifier = Modifier
                        .fillMaxWidth()
                        .height(if (isPc) 216.dp else 164.dp)
                        .then(
                            if (isPc) {
                                Modifier.clickable {
                                    when {
                                        busyByOther -> onQuickAction("该设备正在被「${device.controllerLabel}」控制中，可点击提醒对方")
                                        device.online -> onEnterDesktop(false, null, null, null)
                                        else -> onQuickAction("设备当前离线，请确认电脑端 Qlink 正在运行")
                                    }
                                }
                            } else {
                                Modifier
                            }
                        )
                ) {
                    DeviceRealWallpaper(
                        wallpaperB64 = device.wallpaperB64,
                        isPc = isPc,
                        online = effectiveOnline,
                        modifier = Modifier.fillMaxSize()
                    )
                    if (!isPc) {
                        Row(
                            modifier = Modifier
                                .align(Alignment.Center)
                                .clip(RoundedCornerShape(999.dp))
                                .background(Color(0x75000000))
                                .border(1.dp, Color(0x4DFFFFFF), RoundedCornerShape(999.dp))
                                .padding(horizontal = 18.dp, vertical = 8.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(7.dp),
                        ) {
                            Box(
                                Modifier
                                    .size(7.dp)
                                    .clip(CircleShape)
                                    .background(if (effectiveOnline) OnlineGreen else Color(0xFF9CA3AF))
                            )
                            Text(
                                text = when {
                                    isSelf -> "当前移动设备 · 在线"
                                    effectiveOnline -> "移动设备 · 在线"
                                    else -> "移动设备 · 离线"
                                },
                                color = Color.White,
                                fontSize = 14.sp,
                                fontWeight = FontWeight.SemiBold,
                            )
                        }
                    } else if (busyByOther) {
                        Column(
                            modifier = Modifier.align(Alignment.Center),
                            horizontalAlignment = Alignment.CenterHorizontally,
                            verticalArrangement = Arrangement.spacedBy(9.dp),
                        ) {
                            Row(
                                modifier = Modifier
                                    .clip(CircleShape)
                                    .background(Color(0x9E121620))
                                    .border(0.9.dp, Color(0x73FF9F0A), CircleShape)
                                    .padding(horizontal = 16.dp, vertical = 8.dp),
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(6.dp),
                            ) {
                                Box(Modifier.size(7.dp).clip(CircleShape).background(Color(0xFFFF9F0A)))
                                Text(
                                    "正在被「${device.controllerLabel}」控制",
                                    color = Color.White,
                                    fontSize = 13.5.sp,
                                    fontWeight = FontWeight.SemiBold,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                )
                            }
                            Row(
                                horizontalArrangement = Arrangement.spacedBy(10.dp),
                                verticalAlignment = Alignment.CenterVertically,
                            ) {
                                if (onNudge != null) {
                                    Surface(
                                        onClick = { if (!isNudging) onNudge() },
                                        shape = CircleShape,
                                        color = Color(0xFFFF9F0A).copy(alpha = if (isNudging) 0.62f else 0.94f),
                                        shadowElevation = 6.dp,
                                    ) {
                                        Row(
                                            modifier = Modifier.padding(horizontal = 16.dp, vertical = 8.dp),
                                            verticalAlignment = Alignment.CenterVertically,
                                            horizontalArrangement = Arrangement.spacedBy(5.dp),
                                        ) {
                                            Icon(Icons.Rounded.NotificationsActive, contentDescription = null, tint = Color.White, modifier = Modifier.size(15.dp))
                                            Text(
                                                if (isNudging) "已发送提醒" else "提醒对方",
                                                color = Color.White,
                                                fontSize = 13.5.sp,
                                                fontWeight = FontWeight.SemiBold,
                                                maxLines = 1,
                                                softWrap = false,
                                            )
                                        }
                                    }
                                }
                                if (onTakeover != null) {
                                    Surface(
                                        onClick = onTakeover,
                                        shape = CircleShape,
                                        color = Color(0xFFE53935).copy(alpha = 0.94f),
                                        shadowElevation = 6.dp,
                                    ) {
                                        Row(
                                            modifier = Modifier.padding(horizontal = 16.dp, vertical = 8.dp),
                                            verticalAlignment = Alignment.CenterVertically,
                                            horizontalArrangement = Arrangement.spacedBy(5.dp),
                                        ) {
                                            Icon(Icons.Rounded.Bolt, contentDescription = null, tint = Color.White, modifier = Modifier.size(15.dp))
                                            Text(
                                                "强制接管",
                                                color = Color.White,
                                                fontSize = 13.5.sp,
                                                fontWeight = FontWeight.SemiBold,
                                                maxLines = 1,
                                                softWrap = false,
                                            )
                                        }
                                    }
                                }
                            }
                        }
                    } else {
                        Row(
                            modifier = Modifier
                                .align(Alignment.Center)
                                .clip(RoundedCornerShape(999.dp))
                                .background(Color(0x75000000))
                                .border(1.dp, Color(0x5AFFFFFF), RoundedCornerShape(999.dp))
                                .padding(horizontal = 22.dp, vertical = 10.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(5.dp)
                        ) {
                            Icon(
                                if (device.online) Icons.Rounded.PlayArrow else Icons.Rounded.Bedtime,
                                contentDescription = null,
                                tint = Color.White,
                                modifier = Modifier.size(16.dp)
                            )
                            Text(
                                if (device.online) "进入桌面" else "设备离线",
                                color = Color.White,
                                fontSize = 15.sp,
                                fontWeight = FontWeight.SemiBold
                            )
                            if (device.online) {
                                Icon(Icons.AutoMirrored.Rounded.KeyboardArrowRight, contentDescription = null, tint = Color.White, modifier = Modifier.size(18.dp))
                            }
                        }
                    }

                    if (!hw?.screen.isNullOrBlank()) {
                        Row(
                            modifier = Modifier
                                .align(Alignment.BottomStart)
                                .padding(12.dp)
                                .clip(RoundedCornerShape(999.dp))
                                .background(Color(0x70000000))
                                .border(0.8.dp, Color(0x33FFFFFF), RoundedCornerShape(999.dp))
                                .padding(horizontal = 10.dp, vertical = 4.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(5.dp)
                        ) {
                            if (isPc) {
                                QlinkIconDesktopDevice(tint = Color.White, size = 12.dp)
                            } else {
                                QlinkIconMobileDevice(tint = Color.White, size = 12.dp)
                            }
                            Text(hw!!.screen, color = Color.White, fontSize = 11.sp, fontWeight = FontWeight.Medium)
                        }
                    }
                }

                if (isPc) {
                    Row(
                        modifier = Modifier.fillMaxWidth().padding(horizontal = 8.dp, vertical = 12.dp),
                        horizontalArrangement = Arrangement.spacedBy(4.dp)
                    ) {
                        DetailStripAction(
                            iconContent = { QlinkTabFolderIcon(tint = it, size = 20.dp) },
                            label = "文件传输",
                            modifier = Modifier.weight(1f),
                        ) {
                            if (device.online) onQuickAction("ACTION_FILES") else onQuickAction("设备当前离线")
                        }
                        DetailStripAction(
                            iconContent = { QlinkIconEye(tint = it, size = 20.dp) },
                            label = "观看模式",
                            modifier = Modifier.weight(1f),
                        ) {
                            when {
                                busyByOther -> onQuickAction("该设备正在被「${device.controllerLabel}」控制中，可点击提醒对方")
                                device.online -> onEnterDesktop(true, null, null, null)
                                else -> onQuickAction("设备当前离线")
                            }
                        }
                        DetailStripAction(
                            iconContent = { QlinkIconTerminal(tint = it, size = 20.dp) },
                            label = "终端",
                            modifier = Modifier.weight(1f),
                        ) {
                            if (device.online) onQuickAction("ACTION_TERMINAL") else onQuickAction("设备当前离线")
                        }
                        DetailStripAction(
                            iconContent = { QlinkIconTools(tint = it, size = 20.dp) },
                            label = "更多",
                            modifier = Modifier.weight(1f),
                        ) {
                            onQuickAction("ACTION_MORE_TOOLS")
                        }
                    }
                }
            }
        }

        // Req 5 & 11: Quick Launch Desktop Apps (PC devices only)
        if (isPc) {
        val appCtx = LocalContext.current
        val appPrefs = remember(appCtx) { appCtx.getSharedPreferences("qlink_desktop_apps_v2", Context.MODE_PRIVATE) }
        val appKey = "apps_${device.deviceId}"
        var savedApps by remember(device.deviceId) {
            mutableStateOf(loadSavedDesktopApps(appPrefs, appKey))
        }
        var showAddAppDialog by remember { mutableStateOf(false) }
        var showManageAppsDialog by remember { mutableStateOf(false) }
        var appSearchQuery by remember { mutableStateOf("") }
        val selectedTargets = remember { mutableStateListOf<String>() }

        val catalogApps = remember(device.installedApps) {
            if (device.installedApps.isNotEmpty()) device.installedApps else DEFAULT_DESKTOP_APPS_CATALOG
        }

        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically
        ) {
            Text("快速启动", fontSize = 15.sp, fontWeight = FontWeight.Bold, color = TextPrimary)
            Surface(
                onClick = { showManageAppsDialog = true },
                shape = RoundedCornerShape(999.dp),
                color = Color(0xFFE5E7EB),
            ) {
                Row(
                    modifier = Modifier.padding(horizontal = 10.dp, vertical = 5.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(4.dp),
                ) {
                    Icon(Icons.Rounded.GridView, contentDescription = null, tint = TextSecondary, modifier = Modifier.size(13.dp))
                    Text("应用管理", fontSize = 11.5.sp, color = TextSecondary, fontWeight = FontWeight.Medium)
                }
            }
        }

        if (savedApps.isEmpty()) {
            Surface(
                onClick = {
                    appSearchQuery = ""
                    selectedTargets.clear()
                    showAddAppDialog = true
                },
                shape = RoundedCornerShape(16.dp),
                color = Color(0xFFF6F7FA),
                border = BorderStroke(1.dp, Color(0xFFD5D9E2)),
                modifier = Modifier.fillMaxWidth().height(126.dp),
            ) {
                Column(
                    modifier = Modifier.fillMaxSize(),
                    horizontalAlignment = Alignment.CenterHorizontally,
                    verticalArrangement = Arrangement.Center,
                ) {
                    Surface(shape = CircleShape, color = Color(0xFFE5E7EB), modifier = Modifier.size(38.dp)) {
                        Box(contentAlignment = Alignment.Center) {
                            Icon(Icons.Rounded.Add, contentDescription = "添加应用", tint = TextSecondary)
                        }
                    }
                    Spacer(Modifier.height(8.dp))
                    Text("添加应用", color = TextSecondary, fontSize = 13.sp, fontWeight = FontWeight.Medium)
                }
            }
        } else {
            Card(
                shape = RoundedCornerShape(18.dp),
                colors = CardDefaults.cardColors(containerColor = CardWhite),
                modifier = Modifier.fillMaxWidth(),
            ) {
                Column(modifier = Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                    savedApps.chunked(4).forEach { rowItems ->
                        Row(modifier = Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                            rowItems.forEach { app ->
                                Column(
                                    modifier = Modifier
                                        .weight(1f)
                                        .clip(RoundedCornerShape(12.dp))
                                        .clickable {
                                            if (device.online) {
                                                onEnterDesktop(false, null, null, app.target)
                                            } else {
                                                onQuickAction("设备当前离线")
                                            }
                                        }
                                        .padding(vertical = 8.dp, horizontal = 4.dp),
                                    horizontalAlignment = Alignment.CenterHorizontally,
                                    verticalArrangement = Arrangement.spacedBy(5.dp),
                                ) {
                                    DesktopAppIconView(app = app, sizeDp = 38)
                                    Text(
                                        app.name,
                                        color = TextPrimary,
                                        fontSize = 11.sp,
                                        maxLines = 1,
                                        overflow = TextOverflow.Ellipsis,
                                    )
                                }
                            }
                            repeat(4 - rowItems.size) {
                                Spacer(Modifier.weight(1f))
                            }
                        }
                    }
                    AppleCapsuleButton(
                        text = "添加电脑桌面应用",
                        onClick = {
                            appSearchQuery = ""
                            selectedTargets.clear()
                            showAddAppDialog = true
                        },
                        containerColor = BrandBlueSoft,
                        contentColor = BrandBlue,
                        height = 42.dp,
                        fontSizeSp = 13.5f,
                        leadingIcon = {
                            Icon(Icons.Rounded.Add, contentDescription = null, tint = BrandBlue, modifier = Modifier.size(16.dp))
                        },
                        modifier = Modifier.fillMaxWidth(),
                    )
                }
            }
        }

        // Issue 3 (Image 8): Custom Apple-style bottom sheet app picker (replacing native Material AlertDialog & sharp Checkboxes)
        if (showAddAppDialog) {
            val filtered = catalogApps.filter {
                appSearchQuery.isBlank() || it.name.contains(appSearchQuery.trim(), ignoreCase = true)
            }
            Dialog(
                onDismissRequest = { showAddAppDialog = false },
                properties = DialogProperties(usePlatformDefaultWidth = false),
            ) {
                Box(
                    modifier = Modifier
                        .fillMaxSize()
                        .background(Color(0x55000000))
                        .clickable(
                            interactionSource = remember { MutableInteractionSource() },
                            indication = null
                        ) { showAddAppDialog = false },
                    contentAlignment = Alignment.BottomCenter
                ) {
                    Surface(
                        shape = RoundedCornerShape(topStart = 26.dp, topEnd = 26.dp),
                        color = Color(0xFFF5F6FA),
                        shadowElevation = 16.dp,
                        modifier = Modifier
                            .fillMaxWidth()
                            .fillMaxHeight(0.84f)
                            .clickable(
                                interactionSource = remember { MutableInteractionSource() },
                                indication = null
                            ) {}
                    ) {
                        Column(
                            modifier = Modifier
                                .fillMaxSize()
                                .navigationBarsPadding()
                                .padding(horizontal = 16.dp),
                        ) {
                            // Grab Handle
                            Box(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .padding(top = 10.dp, bottom = 6.dp),
                                contentAlignment = Alignment.Center
                            ) {
                                Box(
                                    modifier = Modifier
                                        .width(38.dp)
                                        .height(4.dp)
                                        .clip(CircleShape)
                                        .background(Color(0xFFD1D5DB))
                                )
                            }

                            // Top Bar: 取消 | 添加应用 | 添加
                            Row(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .padding(vertical = 8.dp),
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.SpaceBetween
                            ) {
                                Surface(
                                    onClick = { showAddAppDialog = false },
                                    shape = CircleShape,
                                    color = CardWhite,
                                    shadowElevation = 1.dp
                                ) {
                                    Text(
                                        "取消",
                                        color = BrandBlue,
                                        fontSize = 14.5.sp,
                                        fontWeight = FontWeight.Medium,
                                        modifier = Modifier.padding(horizontal = 16.dp, vertical = 8.dp)
                                    )
                                }
                                Text(
                                    "添加应用",
                                    fontSize = 17.sp,
                                    fontWeight = FontWeight.Bold,
                                    color = TextPrimary
                                )
                                Surface(
                                    onClick = {
                                        if (selectedTargets.isNotEmpty()) {
                                            val picked = catalogApps.filter { selectedTargets.contains(it.target) }
                                            val merged = (savedApps + picked).distinctBy { it.target }
                                            savedApps = merged
                                            saveDesktopApps(appPrefs, appKey, merged)
                                            showAddAppDialog = false
                                            onQuickAction("已添加 ${picked.size} 个桌面应用")
                                        }
                                    },
                                    shape = CircleShape,
                                    color = if (selectedTargets.isNotEmpty()) BrandBlue else CardWhite,
                                    shadowElevation = 1.dp
                                ) {
                                    Text(
                                        if (selectedTargets.isEmpty()) "添加" else "添加(${selectedTargets.size})",
                                        color = if (selectedTargets.isNotEmpty()) Color.White else Color(0xFF9CA3AF),
                                        fontSize = 14.5.sp,
                                        fontWeight = FontWeight.SemiBold,
                                        modifier = Modifier.padding(horizontal = 16.dp, vertical = 8.dp)
                                    )
                                }
                            }

                            Spacer(Modifier.height(6.dp))

                            // Soft Pill Search Bar (no black outline)
                            Row(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .height(42.dp)
                                    .clip(RoundedCornerShape(12.dp))
                                    .background(Color(0xFFE9ECF2))
                                    .padding(horizontal = 12.dp),
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(8.dp)
                            ) {
                                Icon(Icons.Rounded.Search, contentDescription = null, tint = TextSecondary, modifier = Modifier.size(18.dp))
                                Box(modifier = Modifier.weight(1f), contentAlignment = Alignment.CenterStart) {
                                    if (appSearchQuery.isEmpty()) {
                                        Text("查找应用", fontSize = 14.5.sp, color = TextSecondary)
                                    }
                                    BasicTextField(
                                        value = appSearchQuery,
                                        onValueChange = { appSearchQuery = it },
                                        singleLine = true,
                                        textStyle = TextStyle(fontSize = 14.5.sp, color = TextPrimary),
                                        cursorBrush = SolidColor(BrandBlue),
                                        modifier = Modifier.fillMaxWidth()
                                    )
                                }
                                if (appSearchQuery.isNotEmpty()) {
                                    QlinkIconClose(
                                        tint = TextSecondary,
                                        size = 16.dp,
                                        modifier = Modifier.clickable { appSearchQuery = "" },
                                    )
                                }
                            }

                            Spacer(Modifier.height(14.dp))

                            // Grouped White Card List
                            Surface(
                                shape = RoundedCornerShape(18.dp),
                                color = CardWhite,
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .weight(1f)
                                    .padding(bottom = 14.dp)
                            ) {
                                if (filtered.isEmpty()) {
                                    Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
                                        Text("未找到匹配的桌面应用", color = TextSecondary, fontSize = 14.sp)
                                    }
                                } else {
                                    LazyColumn(modifier = Modifier.fillMaxSize()) {
                                        items(filtered, key = { "${it.name}|${it.target}" }) { app ->
                                            val already = savedApps.any { it.target == app.target }
                                            val checked = already || selectedTargets.contains(app.target)
                                            Column {
                                                Row(
                                                    modifier = Modifier
                                                        .fillMaxWidth()
                                                        .clickable(enabled = !already) {
                                                            if (selectedTargets.contains(app.target)) selectedTargets.remove(app.target)
                                                            else selectedTargets.add(app.target)
                                                        }
                                                        .padding(horizontal = 16.dp, vertical = 12.dp),
                                                    verticalAlignment = Alignment.CenterVertically,
                                                    horizontalArrangement = Arrangement.spacedBy(14.dp),
                                                ) {
                                                    QlinkSmoothCheckbox(checked = checked, disabled = already, size = 21.dp)
                                                    DesktopAppIconView(app = app, sizeDp = 32)
                                                    Text(
                                                        app.name,
                                                        color = if (already) TextSecondary else TextPrimary,
                                                        fontSize = 15.5.sp,
                                                        fontWeight = FontWeight.Medium,
                                                        modifier = Modifier.weight(1f),
                                                        maxLines = 1,
                                                        overflow = TextOverflow.Ellipsis,
                                                    )
                                                    if (already) {
                                                        Text("已添加", fontSize = 12.sp, color = TextSecondary)
                                                    }
                                                }
                                                HorizontalDivider(
                                                    color = Color(0xFFF0F2F6),
                                                    thickness = 0.7.dp,
                                                    modifier = Modifier.padding(start = 52.dp)
                                                )
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        if (showManageAppsDialog) {
            AppleModalSheetDialog(
                onDismiss = { showManageAppsDialog = false },
                title = "应用管理",
                primaryLabel = "添加应用",
                onPrimary = {
                    showManageAppsDialog = false
                    appSearchQuery = ""
                    selectedTargets.clear()
                    showAddAppDialog = true
                },
                secondaryLabel = "完成",
                onSecondary = { showManageAppsDialog = false },
            ) {
                if (savedApps.isEmpty()) {
                    Text("暂未添加电脑桌面应用，点击下方添加按钮选择应用。", fontSize = 13.5.sp, color = TextSecondary)
                } else {
                    Column(
                        modifier = Modifier.heightIn(max = 300.dp).verticalScroll(rememberScrollState()),
                        verticalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        savedApps.forEachIndexed { idx, app ->
                            Row(
                                modifier = Modifier.fillMaxWidth().padding(vertical = 4.dp),
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(10.dp),
                            ) {
                                DesktopAppIconView(app = app, sizeDp = 30)
                                Column(modifier = Modifier.weight(1f)) {
                                    Text(app.name, fontSize = 14.sp, fontWeight = FontWeight.Medium, color = TextPrimary, maxLines = 1, overflow = TextOverflow.Ellipsis)
                                    Text(app.target, fontSize = 11.sp, color = TextSecondary, maxLines = 1, overflow = TextOverflow.Ellipsis)
                                }
                                Surface(
                                    onClick = {
                                        val next = savedApps.filterNot { it.target == app.target }
                                        savedApps = next
                                        saveDesktopApps(appPrefs, appKey, next)
                                        onQuickAction("已移除 ${app.name}")
                                    },
                                    shape = CircleShape,
                                    color = Color(0x16DC2626),
                                    modifier = Modifier.size(32.dp),
                                ) {
                                    Box(contentAlignment = Alignment.Center) {
                                        QlinkIconTrash(tint = Color(0xFFDC2626), size = 16.dp)
                                    }
                                }
                            }
                            if (idx < savedApps.lastIndex) HorizontalDivider(color = DividerGray)
                        }
                    }
                }
            }
        }
        } // end if (isPc) Quick Launch Desktop Apps

        // Detailed Hardware Configuration Card
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically
        ) {
            Text("设备配置", fontSize = 15.sp, fontWeight = FontWeight.SemiBold, color = TextSecondary)
            Row(
                modifier = Modifier
                    .clip(RoundedCornerShape(8.dp))
                    .clickable {
                        clipboard.setText(AnnotatedString(device.shortId.ifBlank { device.deviceId }))
                        onQuickAction("已复制设备编号")
                    }
                    .padding(horizontal = 6.dp, vertical = 3.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(4.dp)
            ) {
                Text("ID ${device.formattedShortId}", fontSize = 12.sp, fontFamily = FontFamily.Monospace, color = BrandBlue, fontWeight = FontWeight.Medium)
                QlinkIconClipboard(tint = BrandBlue, size = 13.dp)
            }
        }

        Card(
            shape = RoundedCornerShape(18.dp),
            colors = CardDefaults.cardColors(containerColor = CardWhite),
            modifier = Modifier.fillMaxWidth()
        ) {
            Column(modifier = Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(11.dp)) {
                if (isPc) {
                    InfoKvRow("处理器", hw?.cpu?.ifBlank { null } ?: "等待上报")
                    HorizontalDivider(color = DividerGray)
                    InfoKvRow("显卡", hw?.gpu?.ifBlank { null } ?: "等待上报")
                    HorizontalDivider(color = DividerGray)
                    InfoKvRow("内存", if ((hw?.ramGb ?: 0) > 0) "${hw!!.ramGb} GB" else "—")
                    HorizontalDivider(color = DividerGray)
                    InfoKvRow("显示器", hw?.screen?.ifBlank { null } ?: "—")
                    HorizontalDivider(color = DividerGray)
                    InfoKvRow("操作系统", hw?.osVersion?.ifBlank { null } ?: device.osName.uppercase())
                    HorizontalDivider(color = DividerGray)
                    InfoKvRow("局域网 IP", hw?.lanIp?.ifBlank { null } ?: "—")
                    HorizontalDivider(color = DividerGray)
                    InfoKvRow("主机名", device.hostname)
                } else {
                    InfoKvRow("芯片", hw?.cpu?.ifBlank { null } ?: "—")
                    HorizontalDivider(color = DividerGray)
                    InfoKvRow("机型", hw?.gpu?.ifBlank { null } ?: device.hostname)
                    HorizontalDivider(color = DividerGray)
                    InfoKvRow("内存", if ((hw?.ramGb ?: 0) > 0) "${hw!!.ramGb} GB" else "—")
                    HorizontalDivider(color = DividerGray)
                    InfoKvRow("屏幕", hw?.screen?.ifBlank { null } ?: "—")
                    HorizontalDivider(color = DividerGray)
                    InfoKvRow("系统", hw?.osVersion?.ifBlank { null } ?: device.osName.uppercase())
                    HorizontalDivider(color = DividerGray)
                    InfoKvRow("局域网 IP", hw?.lanIp?.ifBlank { null } ?: "—")
                }
            }
        }
    }

    if (showMoreDialog) {
        AppleModalSheetDialog(
            onDismiss = { showMoreDialog = false },
            title = "设备信息",
            primaryLabel = "保存备注",
            primaryEnabled = aliasDraft.trim().isNotEmpty(),
            onPrimary = {
                val t = aliasDraft.trim()
                if (t.isNotEmpty()) {
                    onRename(t)
                    showMoreDialog = false
                }
            },
            secondaryLabel = "关闭",
            onSecondary = { showMoreDialog = false },
        ) {
            AppleTextField(
                value = aliasDraft,
                onValueChange = { aliasDraft = it },
                placeholder = "输入设备备注名称",
            )

            Surface(
                shape = RoundedCornerShape(16.dp),
                color = Color(0xFFF5F6FA),
                modifier = Modifier.fillMaxWidth(),
            ) {
                Column(modifier = Modifier.fillMaxWidth()) {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .clickable {
                                clipboard.setText(AnnotatedString(device.shortId.ifBlank { device.deviceId }))
                                showMoreDialog = false
                                onQuickAction("已复制设备编号")
                            }
                            .padding(horizontal = 14.dp, vertical = 13.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(10.dp)
                    ) {
                        QlinkIconClipboard(tint = BrandBlue, size = 18.dp)
                        Text("复制设备编号 (${device.formattedShortId})", fontSize = 14.sp, color = TextPrimary, maxLines = 1, overflow = TextOverflow.Ellipsis)
                    }

                    HorizontalDivider(color = DividerGray, modifier = Modifier.padding(start = 42.dp))

                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .clickable {
                                onToggleFavorite()
                                showMoreDialog = false
                            }
                            .padding(horizontal = 14.dp, vertical = 13.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(10.dp)
                    ) {
                        Icon(
                            if (device.isFavorite) Icons.Rounded.StarOutline else Icons.Rounded.Star,
                            contentDescription = null,
                            tint = Color(0xFFF59E0B),
                            modifier = Modifier.size(18.dp)
                        )
                        Text(if (device.isFavorite) "取消收藏" else "收藏此设备", fontSize = 14.sp, color = TextPrimary)
                    }

                    if (!isSelf) {
                        HorizontalDivider(color = DividerGray, modifier = Modifier.padding(start = 42.dp))
                        Row(
                            modifier = Modifier
                                .fillMaxWidth()
                                .clickable {
                                    showMoreDialog = false
                                    onRemove()
                                }
                                .padding(horizontal = 14.dp, vertical = 13.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(10.dp)
                        ) {
                            QlinkIconTrash(tint = Color(0xFFDC2626), size = 18.dp)
                            Text("从账号中移除设备", fontSize = 14.sp, color = Color(0xFFDC2626), fontWeight = FontWeight.Medium)
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun DetailStripAction(
    iconContent: @Composable (Color) -> Unit,
    label: String,
    modifier: Modifier = Modifier,
    onClick: () -> Unit,
) {
    Column(
        modifier = modifier
            .clip(RoundedCornerShape(14.dp))
            .clickable { onClick() }
            .padding(vertical = 6.dp, horizontal = 4.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.spacedBy(6.dp)
    ) {
        Box(
            modifier = Modifier
                .size(40.dp)
                .clip(CircleShape)
                .background(Color(0xFFF2F5FA)),
            contentAlignment = Alignment.Center,
        ) {
            iconContent(TextPrimary)
        }
        Text(
            label,
            fontSize = 12.sp,
            fontWeight = FontWeight.Medium,
            color = TextPrimary,
            maxLines = 1,
            softWrap = false,
            overflow = TextOverflow.Ellipsis,
        )
    }
}

@Composable
private fun InfoKvRow(k: String, v: String) {
    Row(
        modifier = Modifier.fillMaxWidth(),
        horizontalArrangement = Arrangement.spacedBy(12.dp),
        verticalAlignment = Alignment.Top,
    ) {
        Text(
            k,
            fontSize = 13.sp,
            color = TextSecondary,
            maxLines = 1,
            softWrap = false,
            modifier = Modifier.widthIn(min = 68.dp),
        )
        Text(
            v,
            fontSize = 13.sp,
            color = TextPrimary,
            fontWeight = FontWeight.Medium,
            textAlign = TextAlign.End,
            maxLines = 2,
            overflow = TextOverflow.Ellipsis,
            modifier = Modifier.weight(1f),
        )
    }
}

@Composable
private fun QrAuthConfirmScreen(
    info: QrScanInfo,
    onConfirm: () -> Unit,
    onCancel: () -> Unit,
) {
    val osTitle = if (info.osName.lowercase().contains("win")) "Windows" else info.osName
    Column(
        modifier = Modifier
            .fillMaxSize()
            .background(CardWhite)
            .statusBarsPadding()
            .navigationBarsPadding()
            .padding(horizontal = 24.dp, vertical = 14.dp),
        horizontalAlignment = Alignment.CenterHorizontally
    ) {
        Row(modifier = Modifier.fillMaxWidth()) {
            Surface(
                shape = CircleShape,
                color = BgCanvas,
                modifier = Modifier.size(40.dp).clickable { onCancel() }
            ) {
                Box(contentAlignment = Alignment.Center) {
                    Icon(Icons.AutoMirrored.Rounded.ArrowBack, contentDescription = "返回", tint = TextPrimary)
                }
            }
        }

        Spacer(Modifier.height(38.dp))
        AppLogoBadge(sizeDp = 64)
        Spacer(Modifier.height(18.dp))
        Text("登录至 $osTitle", fontSize = 22.sp, fontWeight = FontWeight.Bold, color = TextPrimary)
        Spacer(Modifier.height(22.dp))

        Card(
            shape = RoundedCornerShape(16.dp),
            colors = CardDefaults.cardColors(containerColor = BgCanvas),
            modifier = Modifier.fillMaxWidth()
        ) {
            Column(modifier = Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
                InfoKvRow("设备", info.deviceName)
            }
        }

        Spacer(Modifier.weight(1f))

        AppleCapsuleButton(
            text = "确认登录",
            onClick = onConfirm,
            containerColor = BrandBlue,
            height = 50.dp,
            fontSizeSp = 16f,
            modifier = Modifier.fillMaxWidth(),
        )
        Spacer(Modifier.height(10.dp))
        AppleCapsuleButton(
            text = "取消",
            onClick = onCancel,
            containerColor = BrandBlueSoft,
            contentColor = BrandBlue,
            height = 48.dp,
            fontSizeSp = 15f,
            modifier = Modifier.fillMaxWidth(),
        )
        Spacer(Modifier.height(16.dp))
    }
}

@Composable
private fun RemoteAssistTab(
    favorites: List<AccountDevice>,
    onConnectPartner: (String, String) -> Unit,
    onOpenDevice: (AccountDevice) -> Unit,
) {
    val context = LocalContext.current
    var partnerId by remember { mutableStateOf("") }
    var assistCode by remember { mutableStateOf("") }
    var showRecentDialog by remember { mutableStateOf(false) }
    var showFavoritesDialog by remember { mutableStateOf(false) }
    var recentList by remember { mutableStateOf(loadRecentConnections(context)) }

    Column(
        modifier = Modifier
            .fillMaxSize()
            .verticalScroll(rememberScrollState())
            .padding(horizontal = 18.dp, vertical = 12.dp),
        verticalArrangement = Arrangement.spacedBy(16.dp)
    ) {
        Text("远程协助", fontSize = 26.sp, fontWeight = FontWeight.Bold, color = TextPrimary)

        Card(
            shape = RoundedCornerShape(20.dp),
            colors = CardDefaults.cardColors(containerColor = CardWhite),
            modifier = Modifier.fillMaxWidth()
        ) {
            Column(modifier = Modifier.padding(18.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
                Text("连接伙伴设备", fontSize = 16.sp, fontWeight = FontWeight.SemiBold, color = TextPrimary)
                AppleTextField(
                    value = partnerId,
                    onValueChange = { partnerId = it },
                    placeholder = "输入 9 位设备编号或永久 ID",
                )
                AppleTextField(
                    value = assistCode,
                    onValueChange = { assistCode = it },
                    placeholder = "协助验证码 (同账号直连可留空)",
                )
                AppleCapsuleButton(
                    text = "开始远控",
                    onClick = {
                        val cleaned = partnerId.replace(" ", "").trim()
                        val cleanCode = assistCode.trim()
                        if (cleaned.isNotEmpty()) {
                            onConnectPartner(cleaned, cleanCode)
                            recentList = loadRecentConnections(context)
                        }
                    },
                    enabled = partnerId.isNotBlank(),
                    containerColor = BrandBlue,
                    height = 48.dp,
                    fontSizeSp = 15.5f,
                    modifier = Modifier.fillMaxWidth(),
                )

                // Req 4: Recent Connections | Favorite Devices (iOS-unified link bar)
                Row(
                    modifier = Modifier.fillMaxWidth().padding(top = 4.dp),
                    horizontalArrangement = Arrangement.Center,
                    verticalAlignment = Alignment.CenterVertically
                ) {
                    Text(
                        "最近连接",
                        fontSize = 13.5.sp,
                        fontWeight = FontWeight.Medium,
                        color = BrandBlue,
                        modifier = Modifier
                            .clip(RoundedCornerShape(8.dp))
                            .clickable {
                                recentList = loadRecentConnections(context)
                                showRecentDialog = true
                            }
                            .padding(horizontal = 12.dp, vertical = 6.dp)
                    )
                    Box(
                        modifier = Modifier
                            .width(1.dp)
                            .height(14.dp)
                            .background(Color(0xFFD1D5DB))
                    )
                    Text(
                        "收藏设备",
                        fontSize = 13.5.sp,
                        fontWeight = FontWeight.Medium,
                        color = BrandBlue,
                        modifier = Modifier
                            .clip(RoundedCornerShape(8.dp))
                            .clickable { showFavoritesDialog = true }
                            .padding(horizontal = 12.dp, vertical = 6.dp)
                    )
                }
            }
        }

        if (favorites.isNotEmpty()) {
            Text("常用收藏", fontSize = 15.sp, fontWeight = FontWeight.SemiBold, color = TextSecondary)
            favorites.forEach { dev ->
                DeviceWallpaperCard(device = dev, isSelf = false, onClick = { onOpenDevice(dev) })
            }
        }
    }

    if (showRecentDialog) {
        AppleModalSheetDialog(
            onDismiss = { showRecentDialog = false },
            title = "最近连接",
            primaryLabel = null,
            secondaryLabel = "关闭",
            onSecondary = { showRecentDialog = false },
        ) {
            if (recentList.isEmpty()) {
                Box(
                    modifier = Modifier.fillMaxWidth().padding(vertical = 22.dp),
                    contentAlignment = Alignment.Center
                ) {
                    Text("暂无最近连接记录", color = TextSecondary, fontSize = 14.sp)
                }
            } else {
                Column(
                    modifier = Modifier.heightIn(max = 300.dp).verticalScroll(rememberScrollState()),
                    verticalArrangement = Arrangement.spacedBy(8.dp)
                ) {
                    recentList.forEach { item ->
                        Surface(
                            shape = RoundedCornerShape(14.dp),
                            color = Color(0xFFF5F6FA),
                            modifier = Modifier.fillMaxWidth()
                        ) {
                            Row(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .clickable {
                                        partnerId = item.targetId
                                        showRecentDialog = false
                                        onConnectPartner(item.targetId, assistCode.trim())
                                    }
                                    .padding(horizontal = 12.dp, vertical = 10.dp),
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(10.dp)
                            ) {
                                Box(
                                    modifier = Modifier.size(36.dp).clip(CircleShape).background(BrandBlueSoft),
                                    contentAlignment = Alignment.Center
                                ) {
                                    Icon(Icons.Rounded.History, contentDescription = null, tint = BrandBlue, modifier = Modifier.size(18.dp))
                                }
                                Column(modifier = Modifier.weight(1f)) {
                                    Text(item.name.ifBlank { item.targetId }, fontSize = 14.sp, fontWeight = FontWeight.SemiBold, color = TextPrimary, maxLines = 1, overflow = TextOverflow.Ellipsis)
                                    Text(item.targetId, fontSize = 12.sp, color = TextSecondary, maxLines = 1, overflow = TextOverflow.Ellipsis)
                                }
                                Surface(
                                    onClick = {
                                        removeRecentConnection(context, item.targetId)
                                        recentList = loadRecentConnections(context)
                                    },
                                    shape = CircleShape,
                                    color = Color(0x16DC2626),
                                    modifier = Modifier.size(30.dp)
                                ) {
                                    Box(contentAlignment = Alignment.Center) {
                                        QlinkIconTrash(tint = Color(0xFFDC2626), size = 15.dp)
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    if (showFavoritesDialog) {
        AppleModalSheetDialog(
            onDismiss = { showFavoritesDialog = false },
            title = "收藏设备",
            primaryLabel = null,
            secondaryLabel = "关闭",
            onSecondary = { showFavoritesDialog = false },
        ) {
            if (favorites.isEmpty()) {
                Box(
                    modifier = Modifier.fillMaxWidth().padding(vertical = 22.dp),
                    contentAlignment = Alignment.Center
                ) {
                    Text("暂无收藏设备，可在设备详情页点击星标收藏", color = TextSecondary, fontSize = 13.sp, textAlign = TextAlign.Center)
                }
            } else {
                Column(
                    modifier = Modifier.heightIn(max = 300.dp).verticalScroll(rememberScrollState()),
                    verticalArrangement = Arrangement.spacedBy(8.dp)
                ) {
                    favorites.forEach { dev ->
                        Surface(
                            shape = RoundedCornerShape(14.dp),
                            color = Color(0xFFF5F6FA),
                            modifier = Modifier.fillMaxWidth()
                        ) {
                            Row(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .clickable {
                                        showFavoritesDialog = false
                                        onOpenDevice(dev)
                                    }
                                    .padding(horizontal = 12.dp, vertical = 10.dp),
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(10.dp)
                            ) {
                                Box(
                                    modifier = Modifier.size(36.dp).clip(CircleShape).background(Color(0xFFFEF3C7)),
                                    contentAlignment = Alignment.Center
                                ) {
                                    Icon(Icons.Rounded.Star, contentDescription = null, tint = Color(0xFFF59E0B), modifier = Modifier.size(18.dp))
                                }
                                Column(modifier = Modifier.weight(1f)) {
                                    Text(dev.label, fontSize = 14.sp, fontWeight = FontWeight.SemiBold, color = TextPrimary, maxLines = 1, overflow = TextOverflow.Ellipsis)
                                    Text(
                                        "${if (dev.online) "在线" else "离线"} · ${dev.formattedShortId}",
                                        fontSize = 12.sp,
                                        color = if (dev.online) OnlineGreen else TextSecondary
                                    )
                                }
                                Icon(Icons.AutoMirrored.Rounded.KeyboardArrowRight, contentDescription = null, tint = TextSecondary, modifier = Modifier.size(18.dp))
                            }
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun GroupedProfileAccordionRow(
    icon: ImageVector,
    iconBg: Color = Color(0xFFF0F2F6),
    title: String,
    subtitle: String,
    expanded: Boolean,
    onToggle: () -> Unit,
    inlineTrailingValue: String? = null,
    content: @Composable ColumnScope.() -> Unit,
) {
    val rot by animateFloatAsState(
        targetValue = if (expanded) 90f else 0f,
        animationSpec = spring(stiffness = Spring.StiffnessMediumLow),
        label = "acc_rot"
    )
    Column {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .clickable { onToggle() }
                .padding(horizontal = 16.dp, vertical = 14.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(14.dp)
        ) {
            Box(
                modifier = Modifier
                    .size(38.dp)
                    .clip(RoundedCornerShape(11.dp))
                    .background(iconBg),
                contentAlignment = Alignment.Center
            ) {
                Icon(icon, contentDescription = null, tint = TextPrimary, modifier = Modifier.size(19.dp))
            }
            Column(modifier = Modifier.weight(1f)) {
                Text(title, fontSize = 15.5.sp, fontWeight = FontWeight.SemiBold, color = TextPrimary)
                if (inlineTrailingValue == null) {
                    Text(subtitle, fontSize = 12.5.sp, color = TextSecondary, maxLines = 1, overflow = TextOverflow.Ellipsis)
                }
            }
            if (inlineTrailingValue != null) {
                Text(inlineTrailingValue, fontSize = 13.5.sp, color = TextSecondary, maxLines = 1)
            }
            Icon(
                Icons.AutoMirrored.Rounded.KeyboardArrowRight,
                contentDescription = null,
                tint = Color(0xFFAEAEB2),
                modifier = Modifier.size(20.dp).rotate(rot)
            )
        }
        AnimatedVisibility(
            visible = expanded,
            enter = expandVertically(spring(stiffness = Spring.StiffnessMediumLow)) + fadeIn(tween(180)),
            exit = shrinkVertically(spring(stiffness = Spring.StiffnessMediumLow)) + fadeOut(tween(140)),
        ) {
            Column(
                modifier = Modifier.padding(start = 16.dp, end = 16.dp, bottom = 16.dp),
                verticalArrangement = Arrangement.spacedBy(11.dp)
            ) {
                HorizontalDivider(color = DividerGray)
                content()
            }
        }
    }
}

private fun generateQrImageBitmap(content: String, sizePx: Int = 520): ImageBitmap? {
    if (content.isBlank()) return null
    return runCatching {
        val hints = mapOf(
            EncodeHintType.CHARACTER_SET to "UTF-8",
            EncodeHintType.MARGIN to 1,
        )
        val matrix = QRCodeWriter().encode(content, BarcodeFormat.QR_CODE, sizePx, sizePx, hints)
        val pixels = IntArray(sizePx * sizePx)
        for (y in 0 until sizePx) {
            val offset = y * sizePx
            for (x in 0 until sizePx) {
                pixels[offset + x] = if (matrix.get(x, y)) AndroidColor.BLACK else AndroidColor.WHITE
            }
        }
        Bitmap.createBitmap(pixels, sizePx, sizePx, Bitmap.Config.ARGB_8888).asImageBitmap()
    }.getOrNull()
}

@Composable
private fun ProfileGroupLabel(text: String) {
    Text(
        text = text,
        fontSize = 12.5.sp,
        fontWeight = FontWeight.SemiBold,
        color = TextSecondary,
        modifier = Modifier
            .fillMaxWidth()
            .padding(start = 10.dp, top = 2.dp, bottom = 0.dp),
    )
}

@Composable
private fun ProfileTab(
    user: AccountUser?,
    token: String,
    deviceModel: String,
    localDeviceId: String,
    hubHttp: String,
    permissionController: AndroidPermissionController,
    forceRelay: Boolean,
    allowPureRelay: Boolean,
    allowCfRelay: Boolean,
    defaultMuted: Boolean,
    keepScreenOn: Boolean,
    showHud: Boolean,
    showMouseButtons: Boolean,
    bgGraceSec: Int,
    onBgGraceSecChanged: (Int) -> Unit,
    onToggleForceRelay: () -> Unit,
    onAllowPureRelayChanged: (Boolean) -> Unit,
    onAllowCfRelayChanged: (Boolean) -> Unit,
    onToggleDefaultMuted: () -> Unit,
    onToggleKeepScreenOn: () -> Unit,
    onToggleHud: () -> Unit,
    onToggleMouseButtons: () -> Unit,
    onUpdateHub: (String) -> Unit,
    onUserUpdated: (AccountUser, String?) -> Unit,
    onScanQr: () -> Unit,
    autoCheckUpdate: Boolean,
    checkingUpdate: Boolean,
    onToggleAutoCheckUpdate: () -> Unit,
    onCheckUpdate: () -> Unit,
    activeSubPage: String?,
    onChangeSubPage: (String?) -> Unit,
    onToast: (String) -> Unit,
    onLogout: () -> Unit,
) {
    val scope = rememberCoroutineScope()
    val clipboard = LocalClipboardManager.current
    var serverDraft by remember(hubHttp) { mutableStateOf(hubHttp) }
    var displayDraft by remember(user?.displayName) { mutableStateOf(user?.displayName.orEmpty()) }

    var bindChannel by remember { mutableStateOf<String?>(null) }
    var bindTarget by remember { mutableStateOf("") }
    var bindCode by remember { mutableStateOf("") }
    var bindCooldown by remember { mutableIntStateOf(0) }

    var pwOpen by remember { mutableStateOf(false) }
    var curPw by remember { mutableStateOf("") }
    var newPw by remember { mutableStateOf("") }

    // 2FA (TOTP) state
    var totpSetupData by remember { mutableStateOf<TotpSetupResult?>(null) }
    var totpVerifyCode by remember { mutableStateOf("") }
    var totpActionMode by remember { mutableStateOf<String?>(null) } // "disable" | "regen"
    var totpActionCode by remember { mutableStateOf("") }
    var totpInlineError by remember { mutableStateOf<String?>(null) }
    var recoveryCodesDialog by remember { mutableStateOf<List<String>?>(null) }

    var serverOpen by remember { mutableStateOf(false) }
    var healthInfo by remember { mutableStateOf<HubHealth?>(null) }
    var busy by remember { mutableStateOf(false) }
    var pureRelayBusy by remember { mutableStateOf(false) }
    var cfRelayBusy by remember { mutableStateOf(false) }

    // Req 12: Personal Info & Edit Profile modal state
    val context = LocalContext.current
    val hostActivity = remember(context) { AndroidPermissionController.findActivity(context) }
    val permSnap = permissionController.snapshot
    var permSettingsDialog by remember { mutableStateOf<Pair<String, String>?>(null) }

    val micSettingsPermLauncher = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
        val next = permissionController.onPermissionResult(hostActivity, Manifest.permission.RECORD_AUDIO, granted)
        if (!granted && next == PermissionState.PERMANENTLY_DENIED) {
            permSettingsDialog = "需要麦克风权限" to "麦克风权限已被拒绝，请前往系统设置手动开启。"
        }
    }
    val cameraSettingsPermLauncher = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
        val next = permissionController.onPermissionResult(hostActivity, Manifest.permission.CAMERA, granted)
        if (!granted && next == PermissionState.PERMANENTLY_DENIED) {
            permSettingsDialog = "需要相机权限" to "相机权限已被拒绝，请前往系统设置手动开启。"
        }
    }
    val notifSettingsPermLauncher = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
        val next = permissionController.onPermissionResult(hostActivity, Manifest.permission.POST_NOTIFICATIONS, granted)
        if (!granted && next == PermissionState.PERMANENTLY_DENIED) {
            permissionController.openNotificationSettings(context)
        }
    }
    val legacyStorageSettingsLauncher = rememberLauncherForActivityResult(
        ActivityResultContracts.RequestMultiplePermissions(),
    ) { results ->
        val snap = permissionController.onMultiplePermissionsResult(hostActivity, results = results)
        if (!snap.isStorageGranted && snap.storage == PermissionState.PERMANENTLY_DENIED) {
            permSettingsDialog = "需要存储读写权限" to "存储权限已被拒绝，请前往系统设置手动开启。"
        }
    }

    val remotePrefs = remember { context.getSharedPreferences("qlink_remote_ui_v2", Context.MODE_PRIVATE) }
    var prefClipboardSync by remember { mutableStateOf(remotePrefs.getBoolean("clipboard_sync", true)) }
    var cacheSizeText by remember { mutableStateOf("计算中...") }
    var showLogoutConfirm by remember { mutableStateOf(false) }
    var showLogoutAllConfirm by remember { mutableStateOf(false) }

    var showProfileInfoDialog by remember { mutableStateOf(false) }
    var showEditProfileDialog by remember { mutableStateOf(false) }
    var editProfileError by remember { mutableStateOf<String?>(null) }
    var bioDraft by remember(user?.bio) { mutableStateOf(user?.bio.orEmpty()) }
    var avatarDraft by remember(user?.avatar) { mutableStateOf(user?.avatar.orEmpty()) }
    val isAdmin = user?.isAdminAccount == true
    val appVersionName = remember {
        runCatching {
            @Suppress("DEPRECATION")
            context.packageManager.getPackageInfo(context.packageName, 0).versionName
        }.getOrNull().orEmpty().ifBlank { "2.3.2" }
    }
    val securityChecks = listOf(
        Triple("邮箱验证", user?.emailVerified == true, if (user?.emailVerified == true) "已验证" else "去绑定"),
        Triple("登录密码", user?.hasPassword == true, if (user?.hasPassword == true) "已设置" else "未设置"),
        Triple("两步验证 (2FA)", user?.totpEnabled == true, if (user?.totpEnabled == true) "已开启" else "未开启"),
    )
    val securityScore = securityChecks.count { it.second }
    val securityLevelLabel = when (securityScore) {
        3 -> "高"
        2 -> "中"
        else -> "低"
    }
    val securityLevelColor = when (securityScore) {
        3 -> Color(0xFF16A34A)
        2 -> Color(0xFFD97706)
        else -> Color(0xFFDC2626)
    }
    val securityLevelBg = when (securityScore) {
        3 -> Color(0xFFE8F9EE)
        2 -> Color(0xFFFEF3C7)
        else -> Color(0xFFFEE2E2)
    }

    LaunchedEffect(Unit) {
        val bytes = withContext(Dispatchers.IO) {
            fun dirBytes(f: java.io.File): Long =
                if (!f.exists()) 0L
                else if (f.isFile) f.length()
                else f.listFiles()?.sumOf { dirBytes(it) } ?: 0L
            dirBytes(context.cacheDir)
        }
        val mb = bytes / (1024.0 * 1024.0)
        cacheSizeText = if (mb < 0.1) "0.0 MB" else String.format("%.1f MB", mb)
    }

    LaunchedEffect(bindCooldown) {
        if (bindCooldown > 0) {
            delay(1000)
            bindCooldown -= 1
        }
    }

    val subPageTitle = when (activeSubPage) {
        "account" -> "账号与安全"
        "prefs" -> "远控偏好"
        "network" -> "网络与本机"
        "gestures" -> "操控与手势指南"
        "storage" -> "缓存与存储管理"
        "about" -> "关于 Qlink"
        else -> ""
    }

    AnimatedContent(
        targetState = activeSubPage,
        transitionSpec = {
            if (targetState != null) {
                (slideInHorizontally(tween(240)) { it / 3 } + fadeIn(tween(200)))
                    .togetherWith(fadeOut(tween(160)))
            } else {
                fadeIn(tween(200))
                    .togetherWith(slideOutHorizontally(tween(220)) { it / 3 } + fadeOut(tween(160)))
            }
        },
        label = "profile_subpage",
        modifier = Modifier.fillMaxSize(),
    ) { page ->
        if (page == null) {
            Column(
                modifier = Modifier
                    .fillMaxSize()
                    .verticalScroll(rememberScrollState())
                    .padding(horizontal = 18.dp, vertical = 10.dp),
                verticalArrangement = Arrangement.spacedBy(15.dp),
                horizontalAlignment = Alignment.CenterHorizontally,
            ) {
                // Top-right Apple-style floating "编辑" capsule button
                Row(
                    modifier = Modifier.fillMaxWidth().padding(top = 4.dp),
                    horizontalArrangement = Arrangement.End,
                ) {
                    Surface(
                        onClick = {
                            displayDraft = user?.displayName.orEmpty()
                            bioDraft = user?.bio.orEmpty()
                            avatarDraft = user?.avatar.orEmpty()
                            editProfileError = null
                            showEditProfileDialog = true
                        },
                        shape = CircleShape,
                        color = CardWhite,
                        shadowElevation = 2.dp,
                    ) {
                        Text(
                            "编辑",
                            fontSize = 14.sp,
                            fontWeight = FontWeight.Medium,
                            color = TextPrimary,
                            textAlign = TextAlign.Center,
                            modifier = Modifier.padding(horizontal = 18.dp, vertical = 8.dp),
                        )
                    }
                }

                // Centered Hero Avatar + Name + Email + Role Badge
                Column(
                    horizontalAlignment = Alignment.CenterHorizontally,
                    verticalArrangement = Arrangement.spacedBy(8.dp),
                    modifier = Modifier.padding(bottom = 4.dp),
                ) {
                    Surface(
                        onClick = { showProfileInfoDialog = true },
                        shape = CircleShape,
                        color = if (user?.avatar.isNullOrBlank()) BrandBlueSoft else CardWhite,
                        shadowElevation = 6.dp,
                        modifier = Modifier.size(90.dp),
                    ) {
                        Box(contentAlignment = Alignment.Center) {
                            if (!user?.avatar.isNullOrBlank()) {
                                Text(user?.avatar.orEmpty(), fontSize = 40.sp)
                            } else {
                                Text(
                                    (user?.displayName?.trim()?.take(1)?.ifBlank { null }
                                        ?: user?.username?.trim()?.take(1)?.ifBlank { null }
                                        ?: "Q").uppercase(),
                                    fontSize = 36.sp,
                                    fontWeight = FontWeight.Bold,
                                    color = BrandBlue,
                                )
                            }
                        }
                    }
                    Text(
                        user?.displayName ?: "Qlink",
                        fontSize = 25.sp,
                        fontWeight = FontWeight.Bold,
                        color = TextPrimary,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                    Row(
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        Text(
                            user?.bio?.takeIf { it.isNotBlank() } ?: user?.username.orEmpty(),
                            fontSize = 13.5.sp,
                            color = TextSecondary,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                        Surface(
                            shape = CircleShape,
                            color = Color(0xFFE8EDF5),
                        ) {
                            Text(
                                if (isAdmin) "管理员" else "个人版",
                                fontSize = 11.sp,
                                fontWeight = FontWeight.SemiBold,
                                color = if (isAdmin) Color(0xFF405678) else TextSecondary,
                                modifier = Modifier.padding(horizontal = 8.dp, vertical = 3.dp),
                            )
                        }
                    }
                }

                // Group 1: 账号与安全
                ProfileGroupLabel("账号与安全")
                Card(
                    shape = RoundedCornerShape(22.dp),
                    colors = CardDefaults.cardColors(containerColor = CardWhite),
                    elevation = CardDefaults.cardElevation(defaultElevation = 1.dp),
                    modifier = Modifier.fillMaxWidth()
                ) {
                    ProfileNavRow(
                        iconContent = { QlinkIconShieldCheck(tint = it, size = 19.dp) },
                        title = "账号与安全",
                        subtitle = if (user?.totpEnabled == true) "两步验证已开启" else "资料、密码与两步验证",
                        trailingValue = "安全等级：$securityLevelLabel",
                        onClick = { onChangeSubPage("account") },
                    )
                }

                // Group 2: 远控与操控
                ProfileGroupLabel("远控与操控")
                Card(
                    shape = RoundedCornerShape(22.dp),
                    colors = CardDefaults.cardColors(containerColor = CardWhite),
                    elevation = CardDefaults.cardElevation(defaultElevation = 1.dp),
                    modifier = Modifier.fillMaxWidth()
                ) {
                    Column {
                        ProfileNavRow(
                            iconContent = { QlinkRemoteControlsIcon(tint = it, size = 19.dp) },
                            title = "远控偏好",
                            onClick = { onChangeSubPage("prefs") },
                        )
                        HorizontalDivider(color = DividerGray, modifier = Modifier.padding(start = 66.dp))
                        ProfileNavRow(
                            iconContent = { QlinkIconTouchHand(tint = it, size = 19.dp) },
                            title = "操控与手势指南",
                            onClick = { onChangeSubPage("gestures") },
                        )
                    }
                }

                // Group 3: 网络与本机
                ProfileGroupLabel("网络与本机")
                Card(
                    shape = RoundedCornerShape(22.dp),
                    colors = CardDefaults.cardColors(containerColor = CardWhite),
                    elevation = CardDefaults.cardElevation(defaultElevation = 1.dp),
                    modifier = Modifier.fillMaxWidth()
                ) {
                    ProfileNavRow(
                        iconContent = { QlinkIconDisplays(tint = it, size = 19.dp) },
                        title = "网络与本机",
                        subtitle = "服务器节点、中转与本机标识",
                        trailingValue = healthInfo?.let { "${it.latencyMs} ms" },
                        onClick = { onChangeSubPage("network") },
                    )
                }

                // Group 4: 系统权限与保活
                ProfileGroupLabel("系统权限与保活")
                Card(
                    shape = RoundedCornerShape(22.dp),
                    colors = CardDefaults.cardColors(containerColor = CardWhite),
                    elevation = CardDefaults.cardElevation(defaultElevation = 1.dp),
                    modifier = Modifier.fillMaxWidth()
                ) {
                    val (micFg, micBg) = permissionBadgeColors(permSnap.microphone)
                    val (camFg, camBg) = permissionBadgeColors(permSnap.camera)
                    val (storeFg, storeBg) = permissionBadgeColors(permSnap.storage)
                    val (notifFg, notifBg) = permissionBadgeColors(permSnap.notifications)
                    val (pipLabel, pipFg, pipBg) = when {
                        !permSnap.pipSupported -> Triple("不支持", TextSecondary, Color(0xFFF0F2F6))
                        permSnap.pipAllowed -> Triple("已授权", Color(0xFF16A34A), Color(0xFFE8F9EE))
                        else -> Triple("已拒绝", Color(0xFFDC2626), Color(0xFFFEE2E2))
                    }
                    val (batLabel, batFg, batBg) = if (permSnap.batteryOptimizationIgnored) {
                        Triple("已授权", Color(0xFF16A34A), Color(0xFFE8F9EE))
                    } else {
                        Triple("已优化", Color(0xFFD97706), Color(0xFFFEF3C7))
                    }
                    Column {
                        PermissionStatusRow(
                            iconContent = { QlinkIconMicOn(tint = it, size = 19.dp) },
                            title = "麦克风",
                            subtitle = if (permSnap.microphone == PermissionState.PERMANENTLY_DENIED) {
                                "已被拒绝，点此前往系统设置开启"
                            } else {
                                "用于远程控制双向语音传声"
                            },
                            badgeText = permSnap.microphone.badgeLabel,
                            badgeTextColor = micFg,
                            badgeBgColor = micBg,
                            onClick = {
                                if (permissionController.getMicrophoneState(hostActivity) == PermissionState.GRANTED) {
                                    permissionController.openAppDetailsSettings(context)
                                } else {
                                    permissionController.preparePermissionRequest(Manifest.permission.RECORD_AUDIO)
                                    micSettingsPermLauncher.launch(Manifest.permission.RECORD_AUDIO)
                                }
                            },
                        )
                        HorizontalDivider(color = DividerGray, modifier = Modifier.padding(start = 66.dp))
                        PermissionStatusRow(
                            iconContent = { QlinkScanQrIcon(tint = it, size = 19.dp) },
                            title = "相机",
                            subtitle = if (permSnap.camera == PermissionState.PERMANENTLY_DENIED) {
                                "已被拒绝，点此前往系统设置开启"
                            } else {
                                "仅用于扫码授权登录"
                            },
                            badgeText = permSnap.camera.badgeLabel,
                            badgeTextColor = camFg,
                            badgeBgColor = camBg,
                            onClick = {
                                if (permissionController.getCameraState(hostActivity) == PermissionState.GRANTED) {
                                    permissionController.openAppDetailsSettings(context)
                                } else {
                                    permissionController.preparePermissionRequest(Manifest.permission.CAMERA)
                                    cameraSettingsPermLauncher.launch(Manifest.permission.CAMERA)
                                }
                            },
                        )
                        HorizontalDivider(color = DividerGray, modifier = Modifier.padding(start = 66.dp))
                        PermissionStatusRow(
                            iconContent = { QlinkTabFolderIcon(tint = it, size = 19.dp) },
                            title = "所有文件访问",
                            subtitle = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                                "用于文件传输与电脑访问手机目录"
                            } else {
                                "旧版存储读写权限，用于本地文件浏览"
                            },
                            badgeText = permSnap.storage.badgeLabel,
                            badgeTextColor = storeFg,
                            badgeBgColor = storeBg,
                            onClick = {
                                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                                    permissionController.openAllFilesAccessSettings(context)
                                } else {
                                    if (permissionController.getStorageState(hostActivity) == PermissionState.GRANTED) {
                                        permissionController.openAppDetailsSettings(context)
                                    } else {
                                        permissionController.preparePermissionRequests(
                                            AndroidPermissionController.LEGACY_STORAGE_PERMISSIONS,
                                        )
                                        legacyStorageSettingsLauncher.launch(
                                            AndroidPermissionController.LEGACY_STORAGE_PERMISSIONS,
                                        )
                                    }
                                }
                            },
                        )
                        HorizontalDivider(color = DividerGray, modifier = Modifier.padding(start = 66.dp))
                        PermissionStatusRow(
                            iconContent = { Icon(Icons.Rounded.NotificationsActive, contentDescription = null, tint = it, modifier = Modifier.size(19.dp)) },
                            title = "通知",
                            subtitle = "用于语音传声与传输保活状态提示",
                            badgeText = permSnap.notifications.badgeLabel,
                            badgeTextColor = notifFg,
                            badgeBgColor = notifBg,
                            onClick = {
                                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
                                    permissionController.getNotificationState(hostActivity) != PermissionState.GRANTED
                                ) {
                                    permissionController.preparePermissionRequest(Manifest.permission.POST_NOTIFICATIONS)
                                    notifSettingsPermLauncher.launch(Manifest.permission.POST_NOTIFICATIONS)
                                } else {
                                    permissionController.openNotificationSettings(context)
                                }
                            },
                        )
                        HorizontalDivider(color = DividerGray, modifier = Modifier.padding(start = 66.dp))
                        PermissionStatusRow(
                            iconContent = { QlinkIconPip(tint = it, size = 19.dp) },
                            title = "画中画",
                            subtitle = "切出应用时小窗悬浮查看远控画面",
                            badgeText = pipLabel,
                            badgeTextColor = pipFg,
                            badgeBgColor = pipBg,
                            onClick = {
                                if (permSnap.pipSupported) {
                                    permissionController.openAppDetailsSettings(context)
                                } else {
                                    onToast("当前系统不支持画中画功能")
                                }
                            },
                        )
                        HorizontalDivider(color = DividerGray, modifier = Modifier.padding(start = 66.dp))
                        PermissionStatusRow(
                            iconContent = { Icon(Icons.Rounded.Bolt, contentDescription = null, tint = it, modifier = Modifier.size(19.dp)) },
                            title = "电池后台保活",
                            subtitle = if (permSnap.batteryOptimizationIgnored) {
                                "已设为无限制，切后台连接更稳"
                            } else {
                                "系统省电可能中断后台远控，建议设为无限制"
                            },
                            badgeText = batLabel,
                            badgeTextColor = batFg,
                            badgeBgColor = batBg,
                            onClick = { permissionController.openBatteryOptimizationSettings(context) },
                        )
                        HorizontalDivider(color = DividerGray, modifier = Modifier.padding(start = 66.dp))
                        Column(
                            modifier = Modifier
                                .fillMaxWidth()
                                .padding(horizontal = 16.dp, vertical = 13.dp),
                            verticalArrangement = Arrangement.spacedBy(10.dp),
                        ) {
                            Row(
                                modifier = Modifier.fillMaxWidth(),
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(14.dp),
                            ) {
                                Box(
                                    modifier = Modifier
                                        .size(38.dp)
                                        .clip(RoundedCornerShape(11.dp))
                                        .background(Color(0xFFF0F2F6)),
                                    contentAlignment = Alignment.Center,
                                ) {
                                    Icon(
                                        imageVector = Icons.Rounded.Bedtime,
                                        contentDescription = null,
                                        tint = TextPrimary,
                                        modifier = Modifier.size(19.dp),
                                    )
                                }
                                Column(modifier = Modifier.weight(1f)) {
                                    Text(
                                        text = "后台保活宽限期",
                                        fontSize = 15.sp,
                                        fontWeight = FontWeight.SemiBold,
                                        color = TextPrimary,
                                    )
                                    Text(
                                        text = "切后台暂停画面保活，到期零耗电休眠，返回自动续连",
                                        fontSize = 12.sp,
                                        color = TextSecondary,
                                        maxLines = 1,
                                        overflow = TextOverflow.Ellipsis,
                                    )
                                }
                            }
                            Row(
                                modifier = Modifier.fillMaxWidth(),
                                horizontalArrangement = Arrangement.spacedBy(6.dp),
                                verticalAlignment = Alignment.CenterVertically,
                            ) {
                                QlinkKeepAliveService.VALID_BG_GRACE_OPTIONS_SEC.forEach { sec ->
                                    val selected = (bgGraceSec == sec)
                                    val weightVal = if (sec == 180) 1.45f else 1f
                                    Surface(
                                        onClick = { onBgGraceSecChanged(sec) },
                                        shape = RoundedCornerShape(10.dp),
                                        color = if (selected) BrandBlue else Color(0xFFF2F4F8),
                                        modifier = Modifier
                                            .weight(weightVal)
                                            .height(34.dp),
                                    ) {
                                        Box(
                                            contentAlignment = Alignment.Center,
                                            modifier = Modifier.padding(horizontal = 4.dp),
                                        ) {
                                            Text(
                                                text = QlinkKeepAliveService.formatGraceOptionLabel(sec),
                                                fontSize = 11.5.sp,
                                                fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Medium,
                                                color = if (selected) Color.White else TextPrimary,
                                                maxLines = 1,
                                                softWrap = false,
                                                overflow = TextOverflow.Ellipsis,
                                            )
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                // Group 5: 通用与关于
                ProfileGroupLabel("通用与关于")
                Card(
                    shape = RoundedCornerShape(22.dp),
                    colors = CardDefaults.cardColors(containerColor = CardWhite),
                    elevation = CardDefaults.cardElevation(defaultElevation = 1.dp),
                    modifier = Modifier.fillMaxWidth()
                ) {
                    Column {
                        ProfileNavRow(
                            iconContent = { QlinkScanQrIcon(tint = it, size = 19.dp) },
                            title = "扫码授权登录",
                            onClick = onScanQr,
                        )
                        HorizontalDivider(color = DividerGray, modifier = Modifier.padding(start = 66.dp))
                        ProfileNavRow(
                            iconContent = { QlinkIconTrash(tint = it, size = 19.dp) },
                            title = "缓存与存储管理",
                            trailingValue = cacheSizeText,
                            onClick = { onChangeSubPage("storage") },
                        )
                        HorizontalDivider(color = DividerGray, modifier = Modifier.padding(start = 66.dp))
                        ProfileNavRow(
                            iconContent = { QlinkIconSettings(tint = it, size = 19.dp) },
                            title = "关于 Qlink",
                            trailingValue = "v$appVersionName",
                            onClick = { onChangeSubPage("about") },
                        )
                    }
                }

                // Independent Clean Logout Capsule Card
                Surface(
                    onClick = { showLogoutConfirm = true },
                    shape = RoundedCornerShape(22.dp),
                    color = CardWhite,
                    shadowElevation = 1.dp,
                    modifier = Modifier.fillMaxWidth().height(54.dp)
                ) {
                    Box(contentAlignment = Alignment.Center) {
                        Text("退出登录", fontSize = 16.sp, fontWeight = FontWeight.SemiBold, color = Color(0xFFC63632))
                    }
                }
                Spacer(Modifier.height(104.dp))
                Spacer(Modifier.navigationBarsPadding())
            }
        } else {
            // ==================== UNIFIED SECONDARY SETTINGS PAGE ====================
            var swipeBackOffsetPx by remember(page) { mutableFloatStateOf(0f) }
            var isDraggingSwipeBack by remember(page) { mutableStateOf(false) }
            val animatedSwipeOffset by animateFloatAsState(
                targetValue = swipeBackOffsetPx,
                animationSpec = spring(stiffness = Spring.StiffnessMediumLow),
                label = "profile_subpage_swipe_back",
            )
            Box(
                modifier = Modifier
                    .fillMaxSize()
                    .graphicsLayer {
                        val effectiveOffset = if (isDraggingSwipeBack) swipeBackOffsetPx else animatedSwipeOffset
                        translationX = effectiveOffset.coerceAtLeast(0f)
                    },
            ) {
                Column(modifier = Modifier.fillMaxSize()) {
                    Box(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(horizontal = 18.dp, vertical = 10.dp),
                    ) {
                        Surface(
                            onClick = { onChangeSubPage(null) },
                            shape = CircleShape,
                            color = CardWhite,
                            shadowElevation = 2.dp,
                            modifier = Modifier.align(Alignment.CenterStart),
                        ) {
                            Row(
                                modifier = Modifier.padding(horizontal = 12.dp, vertical = 8.dp),
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(4.dp),
                            ) {
                                Icon(
                                    Icons.AutoMirrored.Rounded.ArrowBack,
                                    contentDescription = "返回",
                                    tint = TextPrimary,
                                    modifier = Modifier.size(16.dp),
                                )
                                Text("返回", fontSize = 14.sp, fontWeight = FontWeight.Medium, color = TextPrimary)
                            }
                        }
                        Text(
                            text = subPageTitle,
                            fontSize = 17.sp,
                            fontWeight = FontWeight.Bold,
                            color = TextPrimary,
                            textAlign = TextAlign.Center,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                            modifier = Modifier
                                .align(Alignment.Center)
                                .padding(horizontal = 82.dp),
                        )
                    }

                Column(
                    modifier = Modifier
                        .fillMaxSize()
                        .verticalScroll(rememberScrollState())
                        .padding(horizontal = 18.dp, vertical = 6.dp),
                    verticalArrangement = Arrangement.spacedBy(14.dp),
                ) {
                    when (page) {
                        "account" -> {
                            // 1. Security Level Card (低 / 中 / 高)
                            Card(
                                shape = RoundedCornerShape(22.dp),
                                colors = CardDefaults.cardColors(containerColor = CardWhite),
                                elevation = CardDefaults.cardElevation(defaultElevation = 1.dp),
                                modifier = Modifier.fillMaxWidth(),
                            ) {
                                Column(
                                    modifier = Modifier.padding(18.dp),
                                    verticalArrangement = Arrangement.spacedBy(12.dp),
                                ) {
                                    Row(
                                        modifier = Modifier.fillMaxWidth(),
                                        horizontalArrangement = Arrangement.SpaceBetween,
                                        verticalAlignment = Alignment.CenterVertically,
                                    ) {
                                        Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
                                            Text("账号安全等级", fontSize = 15.sp, fontWeight = FontWeight.SemiBold, color = TextPrimary)
                                            Text(
                                                "已完成 $securityScore / 3 项安全保护",
                                                fontSize = 12.sp,
                                                color = TextSecondary,
                                            )
                                        }
                                        Surface(
                                            shape = CircleShape,
                                            color = securityLevelBg,
                                        ) {
                                            Text(
                                                "安全等级：$securityLevelLabel",
                                                fontSize = 12.5.sp,
                                                fontWeight = FontWeight.Bold,
                                                color = securityLevelColor,
                                                modifier = Modifier.padding(horizontal = 12.dp, vertical = 5.dp),
                                            )
                                        }
                                    }
                                    HorizontalDivider(color = DividerGray)
                                    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                                        securityChecks.forEach { (label, done, statusText) ->
                                            Row(
                                                modifier = Modifier.fillMaxWidth(),
                                                horizontalArrangement = Arrangement.SpaceBetween,
                                                verticalAlignment = Alignment.CenterVertically,
                                            ) {
                                                Row(
                                                    verticalAlignment = Alignment.CenterVertically,
                                                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                                                ) {
                                                    Icon(
                                                        imageVector = if (done) Icons.Rounded.CheckCircle else Icons.Rounded.RadioButtonUnchecked,
                                                        contentDescription = null,
                                                        tint = if (done) Color(0xFF16A34A) else Color(0xFFD1D5DB),
                                                        modifier = Modifier.size(18.dp),
                                                    )
                                                    Text(label, fontSize = 13.5.sp, color = TextPrimary)
                                                }
                                                Text(
                                                    statusText,
                                                    fontSize = 12.5.sp,
                                                    fontWeight = FontWeight.Medium,
                                                    color = if (done) Color(0xFF16A34A) else TextSecondary,
                                                )
                                            }
                                        }
                                    }
                                }
                            }

                            // 2. Profile / Avatar Edit (Single Entry) + Email Binding + Password
                            Card(
                                shape = RoundedCornerShape(22.dp),
                                colors = CardDefaults.cardColors(containerColor = CardWhite),
                                elevation = CardDefaults.cardElevation(defaultElevation = 1.dp),
                                modifier = Modifier.fillMaxWidth(),
                            ) {
                                Column(
                                    modifier = Modifier.padding(18.dp),
                                    verticalArrangement = Arrangement.spacedBy(12.dp),
                                ) {
                                    Row(
                                        modifier = Modifier
                                            .fillMaxWidth()
                                            .clickable {
                                                displayDraft = user?.displayName.orEmpty()
                                                bioDraft = user?.bio.orEmpty()
                                                avatarDraft = user?.avatar.orEmpty()
                                                editProfileError = null
                                                showEditProfileDialog = true
                                            }
                                            .padding(vertical = 2.dp),
                                        horizontalArrangement = Arrangement.SpaceBetween,
                                        verticalAlignment = Alignment.CenterVertically,
                                    ) {
                                        Row(
                                            verticalAlignment = Alignment.CenterVertically,
                                            horizontalArrangement = Arrangement.spacedBy(10.dp),
                                            modifier = Modifier.weight(1f),
                                        ) {
                                            Box(
                                                modifier = Modifier
                                                    .size(36.dp)
                                                    .clip(CircleShape)
                                                    .background(BrandBlueSoft),
                                                contentAlignment = Alignment.Center,
                                            ) {
                                                if (!user?.avatar.isNullOrBlank()) {
                                                    Text(user?.avatar.orEmpty(), fontSize = 18.sp)
                                                } else {
                                                    Text(
                                                        (user?.displayName?.trim()?.take(1)?.ifBlank { null } ?: "Q").uppercase(),
                                                        fontSize = 15.sp,
                                                        fontWeight = FontWeight.Bold,
                                                        color = BrandBlue,
                                                    )
                                                }
                                            }
                                            Column(verticalArrangement = Arrangement.spacedBy(1.dp)) {
                                                Text("个人资料与头像", fontSize = 14.sp, color = TextPrimary)
                                                Text(
                                                    user?.displayName.orEmpty().ifBlank { "未设置昵称" },
                                                    fontSize = 12.sp,
                                                    color = TextSecondary,
                                                    maxLines = 1,
                                                    overflow = TextOverflow.Ellipsis,
                                                )
                                            }
                                        }
                                        Text("编辑", fontSize = 13.sp, color = BrandBlue)
                                    }

                                    HorizontalDivider(color = DividerGray)

                                    Row(
                                        modifier = Modifier.fillMaxWidth().clickable {
                                            bindChannel = if (bindChannel == "email") null else "email"
                                            bindTarget = user?.email.orEmpty()
                                            bindCode = ""
                                        }.padding(vertical = 2.dp),
                                        horizontalArrangement = Arrangement.SpaceBetween,
                                        verticalAlignment = Alignment.CenterVertically
                                    ) {
                                        Column {
                                            Text("邮箱", fontSize = 14.sp, color = TextPrimary)
                                            Text(
                                                if (!user?.email.isNullOrBlank()) "${user?.email}${if (user?.emailVerified == true) " · 已验证" else ""}" else "未绑定",
                                                fontSize = 12.sp,
                                                color = TextSecondary
                                            )
                                        }
                                        Text(if (user?.emailVerified == true) "更换" else "绑定", fontSize = 13.sp, color = BrandBlue)
                                    }

                                    AnimatedVisibility(visible = bindChannel == "email") {
                                        Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                                            Row(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalAlignment = Alignment.CenterVertically) {
                                                AppleTextField(
                                                    value = bindTarget,
                                                    onValueChange = { bindTarget = it },
                                                    placeholder = "邮箱地址",
                                                    keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Email),
                                                    modifier = Modifier.weight(1f),
                                                )
                                                AppleCapsuleButton(
                                                    text = if (bindCooldown > 0) "${bindCooldown}s" else "发码",
                                                    onClick = {
                                                        scope.launch {
                                                            busy = true
                                                            runCatching { HubAccountClient.sendBindCode(hubHttp, token, bindTarget.trim(), "email") }
                                                                .onSuccess {
                                                                    bindCooldown = 60
                                                                    onToast("验证码已发送至邮箱")
                                                                }
                                                                .onFailure { onToast(it.message ?: "发送失败") }
                                                            busy = false
                                                        }
                                                    },
                                                    enabled = !busy && bindCooldown == 0 && bindTarget.isNotBlank(),
                                                    containerColor = BrandBlueSoft,
                                                    contentColor = BrandBlue,
                                                    height = 44.dp,
                                                    horizontalPadding = 14.dp,
                                                    fontSizeSp = 13f,
                                                )
                                            }
                                            Row(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalAlignment = Alignment.CenterVertically) {
                                                AppleTextField(
                                                    value = bindCode,
                                                    onValueChange = { bindCode = it.filter { c -> c.isDigit() }.take(6) },
                                                    placeholder = "6 位验证码",
                                                    keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number),
                                                    modifier = Modifier.weight(1f),
                                                )
                                                AppleCapsuleButton(
                                                    text = "确认",
                                                    onClick = {
                                                        scope.launch {
                                                            busy = true
                                                            runCatching { HubAccountClient.verifyBind(hubHttp, token, bindTarget.trim(), bindCode, "email") }
                                                                .onSuccess { updated ->
                                                                    onUserUpdated(updated, null)
                                                                    bindChannel = null
                                                                    bindCode = ""
                                                                    onToast("邮箱验证成功")
                                                                }
                                                                .onFailure { onToast(it.message ?: "验证失败") }
                                                            busy = false
                                                        }
                                                    },
                                                    enabled = !busy && bindCode.length == 6,
                                                    containerColor = BrandBlue,
                                                    height = 44.dp,
                                                    horizontalPadding = 16.dp,
                                                )
                                            }
                                        }
                                    }

                                    HorizontalDivider(color = DividerGray)

                                    Row(
                                        modifier = Modifier.fillMaxWidth().clickable { pwOpen = !pwOpen }.padding(vertical = 2.dp),
                                        horizontalArrangement = Arrangement.SpaceBetween,
                                        verticalAlignment = Alignment.CenterVertically
                                    ) {
                                        Text(if (user?.hasPassword == false) "设置登录密码" else "修改密码", fontSize = 14.sp, color = TextPrimary)
                                        Text(if (pwOpen) "收起" else "设置", fontSize = 13.sp, color = BrandBlue)
                                    }

                                    AnimatedVisibility(visible = pwOpen) {
                                        Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                                            if (user?.hasPassword != false) {
                                                AppleTextField(
                                                    value = curPw,
                                                    onValueChange = { curPw = it },
                                                    placeholder = "当前密码",
                                                    visualTransformation = PasswordVisualTransformation(),
                                                )
                                            }
                                            AppleTextField(
                                                value = newPw,
                                                onValueChange = { newPw = it },
                                                placeholder = "新密码（至少 8 位）",
                                                visualTransformation = PasswordVisualTransformation(),
                                            )
                                            AppleCapsuleButton(
                                                text = "确认修改",
                                                onClick = {
                                                    scope.launch {
                                                        busy = true
                                                        runCatching { HubAccountClient.changePassword(hubHttp, token, curPw, newPw) }
                                                            .onSuccess { (ntok, nusr) ->
                                                                onUserUpdated(nusr, ntok)
                                                                curPw = ""
                                                                newPw = ""
                                                                pwOpen = false
                                                                onToast("密码已修改")
                                                            }
                                                            .onFailure { onToast(it.message ?: "修改失败") }
                                                        busy = false
                                                    }
                                                },
                                                enabled = !busy && (user?.hasPassword == false || curPw.isNotEmpty()) && newPw.length >= 8,
                                                containerColor = BrandBlue,
                                                height = 44.dp,
                                                modifier = Modifier.fillMaxWidth(),
                                            )
                                        }
                                    }
                                }
                            }

                            // 3. Two-Factor Authentication (2FA / TOTP) Card
                            Card(
                                shape = RoundedCornerShape(22.dp),
                                colors = CardDefaults.cardColors(containerColor = CardWhite),
                                elevation = CardDefaults.cardElevation(defaultElevation = 1.dp),
                                modifier = Modifier.fillMaxWidth(),
                            ) {
                                Column(
                                    modifier = Modifier.padding(18.dp),
                                    verticalArrangement = Arrangement.spacedBy(12.dp),
                                ) {
                                    Row(
                                        modifier = Modifier.fillMaxWidth(),
                                        horizontalArrangement = Arrangement.SpaceBetween,
                                        verticalAlignment = Alignment.CenterVertically,
                                    ) {
                                        Column(modifier = Modifier.weight(1f).padding(end = 8.dp), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                                            Text("两步验证 (2FA · TOTP)", fontSize = 14.5.sp, fontWeight = FontWeight.SemiBold, color = TextPrimary)
                                            Text(
                                                if (user?.totpEnabled == true) {
                                                    "已开启 · 剩余 ${user.recoveryCodesRemaining} 个备用恢复码"
                                                } else {
                                                    "默认关闭，绑定验证器 App 后登录需输入 6 位动态码"
                                                },
                                                fontSize = 12.sp,
                                                color = if (user?.totpEnabled == true) Color(0xFF16A34A) else TextSecondary,
                                            )
                                        }
                                        if (user?.totpEnabled != true) {
                                            AppleCapsuleButton(
                                                text = if (totpSetupData != null) "收起" else "开启",
                                                onClick = {
                                                    if (totpSetupData != null) {
                                                        totpSetupData = null
                                                        totpVerifyCode = ""
                                                        totpInlineError = null
                                                    } else {
                                                        scope.launch {
                                                            busy = true
                                                            totpInlineError = null
                                                            runCatching { HubAccountClient.totpSetup(hubHttp, token) }
                                                                .onSuccess { setup ->
                                                                    totpSetupData = setup
                                                                    totpVerifyCode = ""
                                                                }
                                                                .onFailure { onToast(it.message ?: "获取密钥失败") }
                                                            busy = false
                                                        }
                                                    }
                                                },
                                                enabled = !busy,
                                                containerColor = BrandBlue,
                                                height = 36.dp,
                                                horizontalPadding = 16.dp,
                                                fontSizeSp = 13f,
                                            )
                                        }
                                    }

                                    // Setup flow when 2FA is OFF
                                    AnimatedVisibility(visible = user?.totpEnabled != true && totpSetupData != null) {
                                        val setup = totpSetupData
                                        if (setup != null) {
                                            val qrBitmap = remember(setup.otpauthUri) {
                                                generateQrImageBitmap(setup.otpauthUri, 520)
                                            }
                                            Column(
                                                modifier = Modifier.fillMaxWidth(),
                                                horizontalAlignment = Alignment.CenterHorizontally,
                                                verticalArrangement = Arrangement.spacedBy(10.dp),
                                            ) {
                                                HorizontalDivider(color = DividerGray)
                                                Text(
                                                    "使用 Google Authenticator、Microsoft Authenticator 或 Apple 密码扫描下方二维码：",
                                                    fontSize = 12.sp,
                                                    color = TextSecondary,
                                                    modifier = Modifier.fillMaxWidth(),
                                                )
                                                if (qrBitmap != null) {
                                                    Surface(
                                                        shape = RoundedCornerShape(16.dp),
                                                        color = Color.White,
                                                        border = BorderStroke(1.dp, DividerGray),
                                                    ) {
                                                        Image(
                                                            bitmap = qrBitmap,
                                                            contentDescription = "2FA 二维码",
                                                            modifier = Modifier.size(184.dp).padding(10.dp),
                                                        )
                                                    }
                                                }
                                                Surface(
                                                    shape = RoundedCornerShape(12.dp),
                                                    color = Color(0xFFF5F6FA),
                                                    modifier = Modifier.fillMaxWidth(),
                                                ) {
                                                    Row(
                                                        modifier = Modifier.fillMaxWidth().padding(horizontal = 12.dp, vertical = 10.dp),
                                                        horizontalArrangement = Arrangement.SpaceBetween,
                                                        verticalAlignment = Alignment.CenterVertically,
                                                    ) {
                                                        Column(modifier = Modifier.weight(1f).padding(end = 8.dp)) {
                                                            Text("手动输入密钥", fontSize = 11.sp, color = TextSecondary)
                                                            Text(
                                                                setup.secret,
                                                                fontSize = 13.sp,
                                                                fontFamily = FontFamily.Monospace,
                                                                fontWeight = FontWeight.SemiBold,
                                                                color = TextPrimary,
                                                            )
                                                        }
                                                        AppleCapsuleButton(
                                                            text = "复制密钥",
                                                            onClick = {
                                                                clipboard.setText(AnnotatedString(setup.secret))
                                                                onToast("已复制 2FA 密钥")
                                                            },
                                                            containerColor = BrandBlueSoft,
                                                            contentColor = BrandBlue,
                                                            height = 34.dp,
                                                            horizontalPadding = 12.dp,
                                                            fontSizeSp = 12.5f,
                                                        )
                                                    }
                                                }
                                                Row(
                                                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                                                    verticalAlignment = Alignment.CenterVertically,
                                                    modifier = Modifier.fillMaxWidth(),
                                                ) {
                                                    AppleTextField(
                                                        value = totpVerifyCode,
                                                        onValueChange = {
                                                            totpVerifyCode = it.filter { c -> c.isDigit() }.take(6)
                                                            totpInlineError = null
                                                        },
                                                        placeholder = "输入 6 位动态验证码",
                                                        keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number),
                                                        modifier = Modifier.weight(1f),
                                                    )
                                                    AppleCapsuleButton(
                                                        text = "验证开启",
                                                        onClick = {
                                                            scope.launch {
                                                                busy = true
                                                                totpInlineError = null
                                                                runCatching { HubAccountClient.totpConfirm(hubHttp, token, totpVerifyCode) }
                                                                    .onSuccess { res ->
                                                                        val cur = user
                                                                        if (cur != null) {
                                                                            onUserUpdated(
                                                                                cur.copy(
                                                                                    totpEnabled = true,
                                                                                    recoveryCodesRemaining = res.recoveryCodesRemaining,
                                                                                ),
                                                                                null,
                                                                            )
                                                                        }
                                                                        totpSetupData = null
                                                                        totpVerifyCode = ""
                                                                        recoveryCodesDialog = res.recoveryCodes
                                                                        onToast("已开启两步验证")
                                                                    }
                                                                    .onFailure { err ->
                                                                        totpInlineError = err.message ?: "验证码错误，请重试"
                                                                    }
                                                                busy = false
                                                            }
                                                        },
                                                        enabled = !busy && totpVerifyCode.length == 6,
                                                        containerColor = BrandBlue,
                                                        height = 44.dp,
                                                        horizontalPadding = 16.dp,
                                                        fontSizeSp = 13.5f,
                                                    )
                                                }
                                                if (!totpInlineError.isNullOrBlank()) {
                                                    Text(
                                                        totpInlineError.orEmpty(),
                                                        fontSize = 12.sp,
                                                        color = Color(0xFFDC2626),
                                                        modifier = Modifier.fillMaxWidth(),
                                                    )
                                                }
                                            }
                                        }
                                    }

                                    // Management actions when 2FA is ON
                                    if (user?.totpEnabled == true) {
                                        HorizontalDivider(color = DividerGray)
                                        Row(
                                            modifier = Modifier.fillMaxWidth(),
                                            horizontalArrangement = Arrangement.spacedBy(10.dp),
                                        ) {
                                            AppleCapsuleButton(
                                                text = "重新生成恢复码",
                                                onClick = {
                                                    totpActionMode = if (totpActionMode == "regen") null else "regen"
                                                    totpActionCode = ""
                                                    totpInlineError = null
                                                },
                                                containerColor = BrandBlueSoft,
                                                contentColor = BrandBlue,
                                                height = 38.dp,
                                                horizontalPadding = 12.dp,
                                                fontSizeSp = 13f,
                                                modifier = Modifier.weight(1f),
                                            )
                                            AppleCapsuleButton(
                                                text = "关闭两步验证",
                                                onClick = {
                                                    totpActionMode = if (totpActionMode == "disable") null else "disable"
                                                    totpActionCode = ""
                                                    totpInlineError = null
                                                },
                                                containerColor = Color(0xFFFEE2E2),
                                                contentColor = Color(0xFFDC2626),
                                                height = 38.dp,
                                                horizontalPadding = 12.dp,
                                                fontSizeSp = 13f,
                                                modifier = Modifier.weight(1f),
                                            )
                                        }
                                        AnimatedVisibility(visible = totpActionMode != null) {
                                            Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                                                Text(
                                                    if (totpActionMode == "regen") {
                                                        "输入 6 位动态码以重新生成 8 个新的备用恢复码（旧恢复码将立即失效）"
                                                    } else {
                                                        "输入 6 位动态码或备用恢复码以关闭两步验证"
                                                    },
                                                    fontSize = 12.sp,
                                                    color = TextSecondary,
                                                )
                                                Row(
                                                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                                                    verticalAlignment = Alignment.CenterVertically,
                                                ) {
                                                    AppleTextField(
                                                        value = totpActionCode,
                                                        onValueChange = { raw ->
                                                            totpActionCode = raw
                                                                .uppercase()
                                                                .filter { it.isLetterOrDigit() || it == '-' }
                                                                .take(12)
                                                            totpInlineError = null
                                                        },
                                                        placeholder = if (totpActionMode == "regen") "6 位动态码" else "动态码或恢复码",
                                                        modifier = Modifier.weight(1f),
                                                    )
                                                    AppleCapsuleButton(
                                                        text = if (totpActionMode == "regen") "生成" else "确认关闭",
                                                        onClick = {
                                                            val mode = totpActionMode ?: return@AppleCapsuleButton
                                                            scope.launch {
                                                                busy = true
                                                                totpInlineError = null
                                                                if (mode == "regen") {
                                                                    runCatching { HubAccountClient.totpRegenerateRecoveryCodes(hubHttp, token, totpActionCode) }
                                                                        .onSuccess { res ->
                                                                            val cur = user
                                                                            if (cur != null) {
                                                                                onUserUpdated(
                                                                                    cur.copy(recoveryCodesRemaining = res.recoveryCodesRemaining),
                                                                                    null,
                                                                                )
                                                                            }
                                                                            totpActionMode = null
                                                                            totpActionCode = ""
                                                                            recoveryCodesDialog = res.recoveryCodes
                                                                            onToast("已重新生成恢复码")
                                                                        }
                                                                        .onFailure { totpInlineError = it.message ?: "校验失败" }
                                                                } else {
                                                                    runCatching { HubAccountClient.totpDisable(hubHttp, token, totpActionCode) }
                                                                        .onSuccess {
                                                                            val cur = user
                                                                            if (cur != null) {
                                                                                onUserUpdated(
                                                                                    cur.copy(totpEnabled = false, recoveryCodesRemaining = 0),
                                                                                    null,
                                                                                )
                                                                            }
                                                                            totpActionMode = null
                                                                            totpActionCode = ""
                                                                            onToast("已关闭两步验证")
                                                                        }
                                                                        .onFailure { totpInlineError = it.message ?: "关闭失败" }
                                                                }
                                                                busy = false
                                                            }
                                                        },
                                                        enabled = !busy && totpActionCode.trim().length >= 6,
                                                        containerColor = if (totpActionMode == "regen") BrandBlue else Color(0xFFDC2626),
                                                        height = 44.dp,
                                                        horizontalPadding = 16.dp,
                                                        fontSizeSp = 13.5f,
                                                    )
                                                }
                                                if (!totpInlineError.isNullOrBlank()) {
                                                    Text(
                                                        totpInlineError.orEmpty(),
                                                        fontSize = 12.sp,
                                                        color = Color(0xFFDC2626),
                                                    )
                                                }
                                            }
                                        }
                                    }
                                }
                            }

                            // 4. Logout All Devices (with confirmation dialog)
                            Card(
                                shape = RoundedCornerShape(22.dp),
                                colors = CardDefaults.cardColors(containerColor = CardWhite),
                                elevation = CardDefaults.cardElevation(defaultElevation = 1.dp),
                                modifier = Modifier.fillMaxWidth(),
                            ) {
                                Row(
                                    modifier = Modifier.fillMaxWidth().clickable {
                                        showLogoutAllConfirm = true
                                    }.padding(18.dp),
                                    horizontalArrangement = Arrangement.SpaceBetween,
                                    verticalAlignment = Alignment.CenterVertically
                                ) {
                                    Text("下线全部登录设备", fontSize = 14.5.sp, fontWeight = FontWeight.Medium, color = Color(0xFFDC2626))
                                    Icon(Icons.AutoMirrored.Rounded.KeyboardArrowRight, contentDescription = null, tint = TextSecondary, modifier = Modifier.size(18.dp))
                                }
                            }
                        }

                        "prefs" -> {
                            Card(
                                shape = RoundedCornerShape(22.dp),
                                colors = CardDefaults.cardColors(containerColor = CardWhite),
                                elevation = CardDefaults.cardElevation(defaultElevation = 1.dp),
                                modifier = Modifier.fillMaxWidth(),
                            ) {
                                Column(
                                    modifier = Modifier.padding(18.dp),
                                    verticalArrangement = Arrangement.spacedBy(12.dp),
                                ) {
                                    Row(Modifier.fillMaxWidth().padding(vertical = 2.dp), horizontalArrangement = Arrangement.SpaceBetween, verticalAlignment = Alignment.CenterVertically) {
                                        Text("显示详细网络状态", fontSize = 14.5.sp, color = TextPrimary)
                                        AppleCupertinoSwitch(checked = showHud, onCheckedChange = { onToggleHud() }, inactiveTrackColor = Color(0xFFE2E5EC))
                                    }
                                    HorizontalDivider(color = DividerGray)
                                    Row(Modifier.fillMaxWidth().padding(vertical = 2.dp), horizontalArrangement = Arrangement.SpaceBetween, verticalAlignment = Alignment.CenterVertically) {
                                        Text("显示鼠标按键", fontSize = 14.5.sp, color = TextPrimary)
                                        AppleCupertinoSwitch(checked = showMouseButtons, onCheckedChange = { onToggleMouseButtons() }, inactiveTrackColor = Color(0xFFE2E5EC))
                                    }
                                    HorizontalDivider(color = DividerGray)
                                    Row(Modifier.fillMaxWidth().padding(vertical = 2.dp), horizontalArrangement = Arrangement.SpaceBetween, verticalAlignment = Alignment.CenterVertically) {
                                        Text("默认静音进入", fontSize = 14.5.sp, color = TextPrimary)
                                        AppleCupertinoSwitch(checked = defaultMuted, onCheckedChange = { onToggleDefaultMuted() }, inactiveTrackColor = Color(0xFFE2E5EC))
                                    }
                                    HorizontalDivider(color = DividerGray)
                                    Row(Modifier.fillMaxWidth().padding(vertical = 2.dp), horizontalArrangement = Arrangement.SpaceBetween, verticalAlignment = Alignment.CenterVertically) {
                                        Text("双向剪贴板同步", fontSize = 14.5.sp, color = TextPrimary)
                                        AppleCupertinoSwitch(
                                            checked = prefClipboardSync,
                                            onCheckedChange = { v ->
                                                prefClipboardSync = v
                                                remotePrefs.edit().putBoolean("clipboard_sync", v).apply()
                                            },
                                            inactiveTrackColor = Color(0xFFE2E5EC),
                                        )
                                    }
                                    HorizontalDivider(color = DividerGray)
                                    Row(Modifier.fillMaxWidth().padding(vertical = 2.dp), horizontalArrangement = Arrangement.SpaceBetween, verticalAlignment = Alignment.CenterVertically) {
                                        Text("保持屏幕常亮", fontSize = 14.5.sp, color = TextPrimary)
                                        AppleCupertinoSwitch(checked = keepScreenOn, onCheckedChange = { onToggleKeepScreenOn() }, inactiveTrackColor = Color(0xFFE2E5EC))
                                    }
                                }
                            }
                        }

                        "network" -> {
                            Card(
                                shape = RoundedCornerShape(22.dp),
                                colors = CardDefaults.cardColors(containerColor = CardWhite),
                                elevation = CardDefaults.cardElevation(defaultElevation = 1.dp),
                                modifier = Modifier.fillMaxWidth(),
                            ) {
                                Column(
                                    modifier = Modifier.padding(18.dp),
                                    verticalArrangement = Arrangement.spacedBy(12.dp),
                                ) {
                                    Row(
                                        modifier = Modifier.fillMaxWidth(),
                                        horizontalArrangement = Arrangement.SpaceBetween,
                                        verticalAlignment = Alignment.CenterVertically
                                    ) {
                                        Column {
                                            Text("服务器节点", fontSize = 14.5.sp, fontWeight = FontWeight.Medium, color = TextPrimary)
                                            Text(
                                                healthInfo?.let { h -> "在线 · ${h.latencyMs} ms" } ?: if (isAdmin) "管理员可配置" else "官方加速节点 · P2P 优先",
                                                fontSize = 12.sp,
                                                color = if (healthInfo != null) Color(0xFF15803D) else TextSecondary
                                            )
                                        }
                                        Row(horizontalArrangement = Arrangement.spacedBy(4.dp)) {
                                            TextButton(onClick = {
                                                scope.launch {
                                                    runCatching { HubAccountClient.health(hubHttp) }
                                                        .onSuccess {
                                                            healthInfo = it
                                                            onAllowPureRelayChanged(it.allowPureRelay)
                                                            onAllowCfRelayChanged(it.allowCfRelay)
                                                            onToast("节点在线，延迟 ${it.latencyMs} ms")
                                                        }
                                                        .onFailure { onToast("连接失败") }
                                                }
                                            }) { Text("测速", fontSize = 13.sp) }
                                            if (isAdmin) {
                                                TextButton(onClick = { serverOpen = !serverOpen }) {
                                                    Text(if (serverOpen) "收起" else "编辑", fontSize = 13.sp)
                                                }
                                            }
                                        }
                                    }

                                    if (isAdmin) {
                                        AnimatedVisibility(visible = serverOpen) {
                                            Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                                                AppleTextField(
                                                    value = serverDraft,
                                                    onValueChange = { serverDraft = it },
                                                    placeholder = "输入服务器地址",
                                                )
                                                Row(
                                                    horizontalArrangement = Arrangement.spacedBy(8.dp, Alignment.End),
                                                    verticalAlignment = Alignment.CenterVertically,
                                                    modifier = Modifier.fillMaxWidth(),
                                                ) {
                                                    AppleCapsuleButton(
                                                        text = "恢复默认",
                                                        onClick = { serverDraft = HubAccountClient.DEFAULT_HUB_HTTP },
                                                        containerColor = Color(0xFFF0F2F6),
                                                        contentColor = TextPrimary,
                                                        height = 38.dp,
                                                        horizontalPadding = 14.dp,
                                                        fontSizeSp = 13f,
                                                    )
                                                    AppleCapsuleButton(
                                                        text = "保存",
                                                        onClick = { onUpdateHub(serverDraft.trim()); serverOpen = false },
                                                        containerColor = BrandBlue,
                                                        height = 38.dp,
                                                        horizontalPadding = 18.dp,
                                                        fontSizeSp = 13f,
                                                    )
                                                }
                                            }
                                        }
                                    }

                                    HorizontalDivider(color = DividerGray)
                                    Row(
                                        modifier = Modifier.fillMaxWidth().padding(vertical = 2.dp),
                                        horizontalArrangement = Arrangement.SpaceBetween,
                                        verticalAlignment = Alignment.CenterVertically,
                                    ) {
                                        val effectiveAllowRelay = healthInfo?.allowPureRelay ?: allowPureRelay
                                        Column(modifier = Modifier.weight(1f).padding(end = 10.dp)) {
                                            Text("强制中转连接", fontSize = 14.5.sp, color = TextPrimary)
                                            Text(
                                                if (effectiveAllowRelay) "跳过直连与 P2P 打洞，全程走服务器中转"
                                                else "中转服务维护中，暂不可用（不影响 P2P 辅助打洞）",
                                                fontSize = 11.5.sp,
                                                color = if (effectiveAllowRelay) TextSecondary else Color(0xFFD97706),
                                            )
                                        }
                                        AppleCupertinoSwitch(
                                            checked = effectiveAllowRelay && forceRelay,
                                            onCheckedChange = {
                                                if (!effectiveAllowRelay) {
                                                    onToast("中转服务维护中，暂不可用")
                                                } else {
                                                    onToggleForceRelay()
                                                }
                                            },
                                            inactiveTrackColor = Color(0xFFE2E5EC),
                                        )
                                    }

                                    HorizontalDivider(color = DividerGray)
                                    InfoKvRow("本机名称", deviceModel)
                                    HorizontalDivider(color = DividerGray)
                                    Row(
                                        modifier = Modifier.fillMaxWidth().clickable {
                                            clipboard.setText(AnnotatedString(localDeviceId))
                                            onToast("已复制设备标识")
                                        },
                                        horizontalArrangement = Arrangement.SpaceBetween
                                    ) {
                                        Text("设备标识", fontSize = 13.sp, color = TextSecondary)
                                        Text(localDeviceId, fontSize = 13.sp, color = BrandBlue, fontWeight = FontWeight.Medium)
                                    }
                                }
                            }

                            if (isAdmin) {
                                Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                                    Text(
                                        "管理员",
                                        fontSize = 12.sp,
                                        fontWeight = FontWeight.SemiBold,
                                        color = TextSecondary,
                                        modifier = Modifier.padding(horizontal = 6.dp),
                                    )
                                    Card(
                                        shape = RoundedCornerShape(22.dp),
                                        colors = CardDefaults.cardColors(containerColor = CardWhite),
                                        elevation = CardDefaults.cardElevation(defaultElevation = 1.dp),
                                        modifier = Modifier.fillMaxWidth(),
                                    ) {
                                        Column(
                                            modifier = Modifier.padding(18.dp),
                                            verticalArrangement = Arrangement.spacedBy(12.dp),
                                        ) {
                                            Row(
                                                modifier = Modifier.fillMaxWidth().padding(vertical = 2.dp),
                                                horizontalArrangement = Arrangement.SpaceBetween,
                                                verticalAlignment = Alignment.CenterVertically,
                                            ) {
                                                val effectiveAllowRelay = healthInfo?.allowPureRelay ?: allowPureRelay
                                                Column(modifier = Modifier.weight(1f).padding(end = 10.dp)) {
                                                    Text("阿里中转", fontSize = 14.5.sp, color = TextPrimary)
                                                }
                                                AppleCupertinoSwitch(
                                                    checked = effectiveAllowRelay,
                                                    onCheckedChange = { target ->
                                                        if (pureRelayBusy || token.isBlank()) return@AppleCupertinoSwitch
                                                        pureRelayBusy = true
                                                        scope.launch {
                                                            runCatching {
                                                                HubAccountClient.setRelayPolicy(
                                                                    hubHttp = hubHttp,
                                                                    token = token,
                                                                    allowPureRelay = target,
                                                                )
                                                            }.onSuccess { res ->
                                                                onAllowPureRelayChanged(res.allowPureRelay)
                                                                healthInfo = healthInfo?.copy(allowPureRelay = res.allowPureRelay)
                                                                onToast(if (res.allowPureRelay) "已开启阿里中转" else "已关闭阿里中转")
                                                            }.onFailure { err ->
                                                                onToast(err.message ?: "切换失败")
                                                            }
                                                            pureRelayBusy = false
                                                        }
                                                    },
                                                    inactiveTrackColor = Color(0xFFE2E5EC),
                                                )
                                            }

                                            HorizontalDivider(color = DividerGray)

                                            Row(
                                                modifier = Modifier.fillMaxWidth().padding(vertical = 2.dp),
                                                horizontalArrangement = Arrangement.SpaceBetween,
                                                verticalAlignment = Alignment.CenterVertically,
                                            ) {
                                                val effectiveAllowCfRelay = healthInfo?.allowCfRelay ?: allowCfRelay
                                                Column(modifier = Modifier.weight(1f).padding(end = 10.dp)) {
                                                    Text("边缘中转", fontSize = 14.5.sp, color = TextPrimary)
                                                }
                                                AppleCupertinoSwitch(
                                                    checked = effectiveAllowCfRelay,
                                                    onCheckedChange = { target ->
                                                        if (cfRelayBusy || token.isBlank()) return@AppleCupertinoSwitch
                                                        cfRelayBusy = true
                                                        scope.launch {
                                                            runCatching {
                                                                HubAccountClient.setRelayPolicy(
                                                                    hubHttp = hubHttp,
                                                                    token = token,
                                                                    allowCfRelay = target,
                                                                )
                                                            }.onSuccess { res ->
                                                                onAllowCfRelayChanged(res.allowCfRelay)
                                                                healthInfo = healthInfo?.copy(allowCfRelay = res.allowCfRelay)
                                                                onToast(if (res.allowCfRelay) "已开启边缘中转" else "已关闭边缘中转")
                                                            }.onFailure { err ->
                                                                onToast(err.message ?: "切换失败")
                                                            }
                                                            cfRelayBusy = false
                                                        }
                                                    },
                                                    inactiveTrackColor = Color(0xFFE2E5EC),
                                                )
                                            }
                                        }
                                    }
                                }
                            }
                        }

                        "gestures" -> {
                            Card(
                                shape = RoundedCornerShape(22.dp),
                                colors = CardDefaults.cardColors(containerColor = CardWhite),
                                elevation = CardDefaults.cardElevation(defaultElevation = 1.dp),
                                modifier = Modifier.fillMaxWidth(),
                            ) {
                                Column(
                                    modifier = Modifier.padding(18.dp),
                                    verticalArrangement = Arrangement.spacedBy(12.dp),
                                ) {
                                    InfoKvRow("屏幕触控 · 单指轻点", "点击落点（左键）")
                                    HorizontalDivider(color = DividerGray)
                                    InfoKvRow("屏幕触控 · 单指滑动", "未放大时页面滚动 / 放大后平移视野")
                                    HorizontalDivider(color = DividerGray)
                                    InfoKvRow("屏幕触控 · 单指长按", "默认左键拖动（可在操作抽屉切换为右键）")
                                    HorizontalDivider(color = DividerGray)
                                    InfoKvRow("屏幕触控 · 三指长按", "触发鼠标右键")
                                    HorizontalDivider(color = DividerGray)
                                    InfoKvRow("屏幕触控 · 三指轻点", "呼出/收起虚拟鼠标与悬浮鼠键")
                                    HorizontalDivider(color = DividerGray)
                                    InfoKvRow("屏幕触控 · 双击按住拖动", "左键拖拽 / 框选文本")
                                    HorizontalDivider(color = DividerGray)
                                    InfoKvRow("屏幕触控 · 双指轻点", "呼出/收起精准虚拟箭头")
                                    HorizontalDivider(color = DividerGray)
                                    InfoKvRow("屏幕触控 · 双指捏合 / 滑动", "缩放画面 / 放大后双指平移画面")
                                    HorizontalDivider(color = DividerGray)
                                    InfoKvRow("平板触控模式", "原生多点触屏直传 Windows 触控")
                                    HorizontalDivider(color = DividerGray)
                                    InfoKvRow("鼠标指针模式", "单指移光标 · 轻点左键 · 双指轻点右键 · 三指中键")
                                }
                            }
                        }

                        "storage" -> {
                            Card(
                                shape = RoundedCornerShape(22.dp),
                                colors = CardDefaults.cardColors(containerColor = CardWhite),
                                elevation = CardDefaults.cardElevation(defaultElevation = 1.dp),
                                modifier = Modifier.fillMaxWidth(),
                            ) {
                                Row(
                                    modifier = Modifier.fillMaxWidth().padding(18.dp),
                                    horizontalArrangement = Arrangement.SpaceBetween,
                                    verticalAlignment = Alignment.CenterVertically,
                                ) {
                                    Column(modifier = Modifier.weight(1f)) {
                                        Text("临时文件占用：$cacheSizeText", fontSize = 14.5.sp, fontWeight = FontWeight.SemiBold, color = TextPrimary)
                                        Spacer(Modifier.height(3.dp))
                                        Text("清理不会影响登录状态与远控偏好。", fontSize = 12.sp, color = TextSecondary)
                                    }
                                    AppleCapsuleButton(
                                        text = "一键清理",
                                        onClick = {
                                            scope.launch {
                                                withContext(Dispatchers.IO) {
                                                    context.cacheDir.listFiles()?.forEach { runCatching { it.deleteRecursively() } }
                                                }
                                                cacheSizeText = "0.0 MB"
                                                onToast("已清理临时缓存")
                                            }
                                        },
                                        containerColor = BrandBlue,
                                        height = 36.dp,
                                        horizontalPadding = 16.dp,
                                        fontSizeSp = 13f,
                                    )
                                }
                            }
                        }

                        "about" -> {
                            Card(
                                shape = RoundedCornerShape(22.dp),
                                colors = CardDefaults.cardColors(containerColor = CardWhite),
                                elevation = CardDefaults.cardElevation(defaultElevation = 1.dp),
                                modifier = Modifier.fillMaxWidth(),
                            ) {
                                Column(
                                    modifier = Modifier.padding(18.dp),
                                    verticalArrangement = Arrangement.spacedBy(12.dp),
                                ) {
                                    InfoKvRow("客户端版本", "Android v$appVersionName")
                                    HorizontalDivider(color = DividerGray)
                                    InfoKvRow("系统环境", "Android ${Build.VERSION.RELEASE}")
                                    HorizontalDivider(color = DividerGray)
                                    InfoKvRow("安全传输", "端到端加密")
                                    HorizontalDivider(color = DividerGray)
                                    InfoKvRow("连接模式", "局域网 / P2P 优先")
                                }
                            }

                            Spacer(Modifier.height(12.dp))

                            Card(
                                shape = RoundedCornerShape(22.dp),
                                colors = CardDefaults.cardColors(containerColor = CardWhite),
                                elevation = CardDefaults.cardElevation(defaultElevation = 1.dp),
                                modifier = Modifier.fillMaxWidth(),
                            ) {
                                Column(
                                    modifier = Modifier.padding(18.dp),
                                    verticalArrangement = Arrangement.spacedBy(12.dp),
                                ) {
                                    Row(
                                        modifier = Modifier.fillMaxWidth(),
                                        horizontalArrangement = Arrangement.SpaceBetween,
                                        verticalAlignment = Alignment.CenterVertically,
                                    ) {
                                        Column(modifier = Modifier.weight(1f).padding(end = 10.dp)) {
                                            Text("软件更新", fontSize = 15.sp, fontWeight = FontWeight.SemiBold, color = TextPrimary)
                                            Text(
                                                "应用内自动检测、校验并下载新版 APK 覆盖安装",
                                                fontSize = 12.sp,
                                                color = TextSecondary,
                                            )
                                        }
                                        AppleCapsuleButton(
                                            text = if (checkingUpdate) "检查中..." else "检查更新",
                                            onClick = onCheckUpdate,
                                            enabled = !checkingUpdate,
                                            containerColor = BrandBlue,
                                            height = 36.dp,
                                            horizontalPadding = 16.dp,
                                            fontSizeSp = 13f,
                                        )
                                    }
                                    HorizontalDivider(color = DividerGray)
                                    Row(
                                        modifier = Modifier.fillMaxWidth().padding(vertical = 2.dp),
                                        horizontalArrangement = Arrangement.SpaceBetween,
                                        verticalAlignment = Alignment.CenterVertically,
                                    ) {
                                        Column(modifier = Modifier.weight(1f).padding(end = 10.dp)) {
                                            Text("启动时自动检查更新", fontSize = 14.5.sp, color = TextPrimary)
                                            Text("发现新版本时弹出升级提示（远程控制时不打扰）", fontSize = 11.5.sp, color = TextSecondary)
                                        }
                                        AppleCupertinoSwitch(
                                            checked = autoCheckUpdate,
                                            onCheckedChange = { onToggleAutoCheckUpdate() },
                                            inactiveTrackColor = Color(0xFFE2E5EC),
                                        )
                                    }
                                    HorizontalDivider(color = DividerGray)
                                    Row(
                                        modifier = Modifier.fillMaxWidth().padding(vertical = 2.dp),
                                        horizontalArrangement = Arrangement.SpaceBetween,
                                        verticalAlignment = Alignment.CenterVertically,
                                    ) {
                                        Column(modifier = Modifier.weight(1f).padding(end = 10.dp)) {
                                            Text("黑匣子诊断包", fontSize = 14.5.sp, fontWeight = FontWeight.SemiBold, color = TextPrimary)
                                            Text("导出脱敏后的本地诊断日志压缩包，仅手动触发、零后台流量", fontSize = 11.5.sp, color = TextSecondary)
                                        }
                                        AppleCapsuleButton(
                                            text = "导出日志",
                                            onClick = {
                                                scope.launch {
                                                    val res = DevTelemetry.shareZipFile(context, sliceOnly = false)
                                                    res.onFailure { onToast(it.message ?: "导出诊断包失败") }
                                                }
                                            },
                                            containerColor = BrandBlue,
                                            height = 36.dp,
                                            horizontalPadding = 14.dp,
                                            fontSizeSp = 13f,
                                        )
                                    }
                                    HorizontalDivider(color = DividerGray)
                                    var aboutLegalDoc by remember { mutableStateOf<String?>(null) }
                                    Row(
                                        modifier = Modifier.fillMaxWidth().padding(vertical = 2.dp),
                                        horizontalArrangement = Arrangement.SpaceBetween,
                                        verticalAlignment = Alignment.CenterVertically,
                                    ) {
                                        Column(modifier = Modifier.weight(1f).padding(end = 8.dp)) {
                                            Text("协议与隐私保护", fontSize = 14.5.sp, fontWeight = FontWeight.SemiBold, color = TextPrimary)
                                            Text("官方网站 qlinkapp.top · 轻连 Qlink 团队", fontSize = 11.5.sp, color = TextSecondary)
                                        }
                                        Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                                            Surface(
                                                onClick = { aboutLegalDoc = "terms" },
                                                shape = CircleShape,
                                                color = BrandBlueSoft,
                                            ) {
                                                Text("用户协议", color = BrandBlue, fontSize = 12.sp, fontWeight = FontWeight.SemiBold, modifier = Modifier.padding(horizontal = 10.dp, vertical = 6.dp))
                                            }
                                            Surface(
                                                onClick = { aboutLegalDoc = "privacy" },
                                                shape = CircleShape,
                                                color = BrandBlueSoft,
                                            ) {
                                                Text("隐私指引", color = BrandBlue, fontSize = 12.sp, fontWeight = FontWeight.SemiBold, modifier = Modifier.padding(horizontal = 10.dp, vertical = 6.dp))
                                            }
                                        }
                                    }
                                    aboutLegalDoc?.let { kind ->
                                        LegalDocumentDialog(
                                            kind = kind,
                                            onSwitch = { aboutLegalDoc = if (kind == "terms") "privacy" else "terms" },
                                            onDismiss = { aboutLegalDoc = null },
                                            onAgree = { aboutLegalDoc = null },
                                        )
                                    }
                                }
                            }
                        }
                    }
                    Spacer(Modifier.height(16.dp))
                }
            }
                // Dedicated left-edge interactive swipe-back strip (velocity-aware, zero haptic, never blocks scroll/switches)
                Box(
                    modifier = Modifier
                        .align(Alignment.CenterStart)
                        .width(40.dp)
                        .fillMaxHeight()
                        .zIndex(5f)
                        .pointerInput(page) {
                            var totalDragX = 0f
                            val triggerPx = 72.dp.toPx()
                            val flickMinPx = 24.dp.toPx()
                            val velocityTracker = VelocityTracker()
                            detectHorizontalDragGestures(
                                onDragStart = {
                                    totalDragX = 0f
                                    isDraggingSwipeBack = true
                                    velocityTracker.resetTracking()
                                },
                                onHorizontalDrag = { change, dragAmount ->
                                    totalDragX = (totalDragX + dragAmount).coerceAtLeast(0f)
                                    swipeBackOffsetPx = totalDragX
                                    velocityTracker.addPosition(change.uptimeMillis, change.position)
                                },
                                onDragEnd = {
                                    val vx = velocityTracker.calculateVelocity().x
                                    isDraggingSwipeBack = false
                                    if (totalDragX > triggerPx || (totalDragX > flickMinPx && vx > 420f)) {
                                        swipeBackOffsetPx = 0f
                                        onChangeSubPage(null)
                                    } else {
                                        swipeBackOffsetPx = 0f
                                    }
                                },
                                onDragCancel = {
                                    isDraggingSwipeBack = false
                                    totalDragX = 0f
                                    swipeBackOffsetPx = 0f
                                },
                            )
                        }
                )
            }
        }
    }

    permSettingsDialog?.let { (dlgTitle, dlgSub) ->
        AppleModalSheetDialog(
            onDismiss = { permSettingsDialog = null },
            title = dlgTitle,
            subtitle = dlgSub,
            primaryLabel = "前往系统设置",
            onPrimary = {
                permSettingsDialog = null
                permissionController.openAppDetailsSettings(context)
            },
            secondaryLabel = "取消",
            onSecondary = { permSettingsDialog = null },
        )
    }

    if (showLogoutConfirm) {
        AppleModalSheetDialog(
            onDismiss = { showLogoutConfirm = false },
            title = "确认退出当前账号？",
            primaryLabel = "退出登录",
            onPrimary = {
                showLogoutConfirm = false
                onLogout()
            },
            secondaryLabel = "取消",
            onSecondary = { showLogoutConfirm = false },
        ) {
            Text(
                "退出后需要重新登录账号才能访问设备列表与远程协助。",
                fontSize = 13.5.sp,
                color = TextSecondary,
            )
        }
    }

    if (showLogoutAllConfirm) {
        AppleModalSheetDialog(
            onDismiss = { if (!busy) showLogoutAllConfirm = false },
            title = "下线全部登录设备？",
            dismissOnClickOutside = !busy,
            primaryLabel = if (busy) "处理中..." else "确认下线",
            primaryEnabled = !busy,
            onPrimary = {
                scope.launch {
                    busy = true
                    runCatching { HubAccountClient.logoutAll(hubHttp, token) }
                        .onSuccess {
                            showLogoutAllConfirm = false
                            onLogout()
                            onToast("已下线全部设备")
                        }
                        .onFailure { onToast(it.message ?: "操作失败") }
                    busy = false
                }
            },
            secondaryLabel = "取消",
            onSecondary = { if (!busy) showLogoutAllConfirm = false },
        ) {
            Text(
                "所有已登录此账号的手机与电脑端会话都将立即失效，当前设备也将退出登录。",
                fontSize = 13.5.sp,
                color = TextSecondary,
            )
        }
    }

    recoveryCodesDialog?.let { codes ->
        AppleModalSheetDialog(
            onDismiss = { recoveryCodesDialog = null },
            title = "保存备用恢复码",
            subtitle = "共 ${codes.size} 个一次性恢复码，每个仅可使用一次。请妥善保存到安全位置。",
            primaryLabel = "一键复制全部",
            onPrimary = {
                clipboard.setText(AnnotatedString(codes.joinToString("\n")))
                onToast("已复制全部 ${codes.size} 个恢复码")
            },
            secondaryLabel = "我已保存",
            onSecondary = { recoveryCodesDialog = null },
        ) {
            Surface(
                shape = RoundedCornerShape(14.dp),
                color = Color(0xFFF5F6FA),
                modifier = Modifier.fillMaxWidth(),
            ) {
                Column(
                    modifier = Modifier.padding(14.dp),
                    verticalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    codes.chunked(2).forEach { pair ->
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.spacedBy(10.dp),
                        ) {
                            pair.forEach { code ->
                                Surface(
                                    shape = RoundedCornerShape(8.dp),
                                    color = CardWhite,
                                    modifier = Modifier.weight(1f),
                                ) {
                                    Text(
                                        code,
                                        fontSize = 13.5.sp,
                                        fontFamily = FontFamily.Monospace,
                                        fontWeight = FontWeight.SemiBold,
                                        color = TextPrimary,
                                        textAlign = TextAlign.Center,
                                        modifier = Modifier.fillMaxWidth().padding(vertical = 8.dp),
                                    )
                                }
                            }
                            if (pair.size == 1) {
                                Spacer(Modifier.weight(1f))
                            }
                        }
                    }
                }
            }
        }
    }

    // Req 12: Personal Info Overview Sheet (Apple iOS style)
    if (showProfileInfoDialog) {
        AppleModalSheetDialog(
            onDismiss = { showProfileInfoDialog = false },
            title = "个人信息",
            primaryLabel = "编辑资料",
            onPrimary = {
                showProfileInfoDialog = false
                displayDraft = user?.displayName.orEmpty()
                bioDraft = user?.bio.orEmpty()
                avatarDraft = user?.avatar.orEmpty()
                editProfileError = null
                showEditProfileDialog = true
            },
            secondaryLabel = "关闭",
            onSecondary = { showProfileInfoDialog = false },
        ) {
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                Box(
                    modifier = Modifier.size(54.dp).clip(CircleShape).background(BrandBlueSoft),
                    contentAlignment = Alignment.Center
                ) {
                    if (!user?.avatar.isNullOrBlank()) {
                        Text(user?.avatar.orEmpty(), fontSize = 26.sp)
                    } else {
                        Text(
                            (user?.displayName?.take(1) ?: "Q").uppercase(),
                            fontSize = 21.sp,
                            fontWeight = FontWeight.Bold,
                            color = BrandBlue
                        )
                    }
                }
                Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
                    Text(user?.displayName ?: "Qlink 用户", fontSize = 16.sp, fontWeight = FontWeight.Bold, color = TextPrimary, maxLines = 1, overflow = TextOverflow.Ellipsis)
                    Text(if (isAdmin) "系统管理员" else "个人用户", fontSize = 12.sp, color = if (isAdmin) Color(0xFFD97706) else BrandBlue, fontWeight = FontWeight.Medium)
                }
            }
            Surface(
                shape = RoundedCornerShape(16.dp),
                color = Color(0xFFF5F6FA),
                modifier = Modifier.fillMaxWidth(),
            ) {
                Column(modifier = Modifier.padding(14.dp), verticalArrangement = Arrangement.spacedBy(9.dp)) {
                    InfoKvRow("账号", user?.username.orEmpty().ifBlank { "未设置" })
                    HorizontalDivider(color = DividerGray)
                    InfoKvRow("邮箱", user?.email.orEmpty().ifBlank { "未绑定" })
                    HorizontalDivider(color = DividerGray)
                    InfoKvRow("个人简介", user?.bio.orEmpty().ifBlank { "暂未填写个人简介" })
                }
            }
        }
    }

    // Req 12: Edit Personal Info Sheet (Apple iOS style)
    if (showEditProfileDialog) {
        val avatarPresets = listOf("", "🚀", "💻", "🎮", "⚡", "🌟", "🦊", "🐱", "🎨")
        val initialGlyph = (displayDraft.trim().ifBlank { user?.displayName.orEmpty() }.take(1).ifBlank { "Q" }).uppercase()
        AppleModalSheetDialog(
            onDismiss = { if (!busy) showEditProfileDialog = false },
            title = "编辑个人信息",
            dismissOnClickOutside = !busy,
            primaryLabel = if (busy) "保存中..." else "保存",
            primaryEnabled = !busy && displayDraft.isNotBlank(),
            onPrimary = {
                scope.launch {
                    busy = true
                    editProfileError = null
                    runCatching {
                        HubAccountClient.updateProfile(
                            hubHttp = hubHttp,
                            token = token,
                            displayName = displayDraft.trim(),
                            bio = bioDraft.trim(),
                            avatar = avatarDraft.trim(),
                        )
                    }.onSuccess { updated ->
                        onUserUpdated(updated, null)
                        showEditProfileDialog = false
                        onToast("个人资料已更新")
                    }.onFailure { err ->
                        editProfileError = err.message?.ifBlank { null } ?: "保存失败，请检查网络后重试"
                    }
                    busy = false
                }
            },
            secondaryLabel = "取消",
            onSecondary = { if (!busy) showEditProfileDialog = false },
        ) {
            Text("选择头像", fontSize = 12.5.sp, color = TextSecondary, fontWeight = FontWeight.Medium)
            Row(
                modifier = Modifier.fillMaxWidth().horizontalScroll(rememberScrollState()),
                horizontalArrangement = Arrangement.spacedBy(8.dp)
            ) {
                avatarPresets.forEach { preset ->
                    val selected = avatarDraft == preset
                    Box(
                        modifier = Modifier
                            .size(40.dp)
                            .clip(CircleShape)
                            .background(if (selected) BrandBlueSoft else Color(0xFFF3F4F6))
                            .border(
                                width = if (selected) 2.dp else 1.dp,
                                color = if (selected) BrandBlue else Color.Transparent,
                                shape = CircleShape
                            )
                            .clickable {
                                avatarDraft = preset
                                editProfileError = null
                            },
                        contentAlignment = Alignment.Center
                    ) {
                        if (preset.isEmpty()) {
                            Text(
                                initialGlyph,
                                fontSize = 16.sp,
                                fontWeight = FontWeight.Bold,
                                color = BrandBlue,
                            )
                        } else {
                            Text(preset, fontSize = 20.sp)
                        }
                    }
                }
            }
            Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                Text("昵称", fontSize = 12.sp, color = TextSecondary, fontWeight = FontWeight.Medium)
                AppleTextField(
                    value = displayDraft,
                    onValueChange = {
                        displayDraft = it
                        editProfileError = null
                    },
                    placeholder = "输入昵称",
                )
            }
            Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                Text("个人简介", fontSize = 12.sp, color = TextSecondary, fontWeight = FontWeight.Medium)
                AppleTextField(
                    value = bioDraft,
                    onValueChange = {
                        bioDraft = it.take(80)
                        editProfileError = null
                    },
                    placeholder = "介绍一下自己吧...",
                    singleLine = false,
                )
            }
            if (!editProfileError.isNullOrBlank()) {
                Text(
                    text = editProfileError.orEmpty(),
                    fontSize = 12.5.sp,
                    color = Color(0xFFDC2626),
                    modifier = Modifier.fillMaxWidth(),
                )
            }
        }
    }
}

private fun permissionBadgeColors(state: PermissionState): Pair<Color, Color> = when (state) {
    PermissionState.GRANTED -> Color(0xFF16A34A) to Color(0xFFE8F9EE)
    PermissionState.NOT_REQUESTED -> BrandBlue to BrandBlueSoft
    PermissionState.DENIED_CAN_ASK,
    PermissionState.PERMANENTLY_DENIED -> Color(0xFFDC2626) to Color(0xFFFEE2E2)
}

@Composable
private fun PermissionStatusRow(
    iconContent: @Composable (Color) -> Unit,
    title: String,
    subtitle: String,
    badgeText: String,
    badgeTextColor: Color,
    badgeBgColor: Color,
    onClick: () -> Unit,
) {
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .clickable(onClick = onClick)
            .padding(horizontal = 16.dp, vertical = 13.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(14.dp),
    ) {
        Box(
            modifier = Modifier
                .size(38.dp)
                .clip(RoundedCornerShape(11.dp))
                .background(Color(0xFFF0F2F6)),
            contentAlignment = Alignment.Center,
        ) {
            iconContent(TextPrimary)
        }
        Column(modifier = Modifier.weight(1f)) {
            Text(title, fontSize = 15.sp, fontWeight = FontWeight.SemiBold, color = TextPrimary)
            Text(
                subtitle,
                fontSize = 12.sp,
                color = TextSecondary,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        }
        Surface(
            shape = CircleShape,
            color = badgeBgColor,
        ) {
            Text(
                text = badgeText,
                fontSize = 11.5.sp,
                fontWeight = FontWeight.SemiBold,
                color = badgeTextColor,
                maxLines = 1,
                softWrap = false,
                modifier = Modifier.padding(horizontal = 9.dp, vertical = 4.dp),
            )
        }
        Icon(
            Icons.AutoMirrored.Rounded.KeyboardArrowRight,
            contentDescription = null,
            tint = Color(0xFFAEAEB2),
            modifier = Modifier.size(18.dp),
        )
    }
}

@Composable
private fun ProfileNavRow(
    iconContent: @Composable (Color) -> Unit,
    title: String,
    subtitle: String? = null,
    trailingValue: String? = null,
    onClick: () -> Unit,
) {
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .clickable(onClick = onClick)
            .padding(horizontal = 16.dp, vertical = 14.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(14.dp),
    ) {
        Box(
            modifier = Modifier
                .size(38.dp)
                .clip(RoundedCornerShape(11.dp))
                .background(Color(0xFFF0F2F6)),
            contentAlignment = Alignment.Center,
        ) {
            iconContent(TextPrimary)
        }
        Column(modifier = Modifier.weight(1f)) {
            Text(title, fontSize = 15.5.sp, fontWeight = FontWeight.SemiBold, color = TextPrimary)
            if (!subtitle.isNullOrBlank()) {
                Text(
                    subtitle,
                    fontSize = 12.5.sp,
                    color = TextSecondary,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
        }
        if (!trailingValue.isNullOrBlank()) {
            Text(
                trailingValue,
                fontSize = 13.5.sp,
                color = TextSecondary,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        }
        Icon(
            Icons.AutoMirrored.Rounded.KeyboardArrowRight,
            contentDescription = null,
            tint = Color(0xFFAEAEB2),
            modifier = Modifier.size(20.dp),
        )
    }
}

private val DEFAULT_DESKTOP_APPS_CATALOG: List<InstalledDesktopApp> = listOf(
    InstalledDesktopApp("Everything", "Everything.exe"),
    InstalledDesktopApp("Firefox 隐私浏览", "firefox.exe -private-window"),
    InstalledDesktopApp("Firefox", "firefox.exe"),
    InstalledDesktopApp("Google Chrome", "chrome.exe"),
    InstalledDesktopApp("Microsoft Edge", "msedge.exe"),
    InstalledDesktopApp("OBS Studio", "obs64.exe"),
    InstalledDesktopApp("Tailscale", "tailscale-ipn.exe"),
    InstalledDesktopApp("Visual Studio Installer", "vs_installer.exe"),
    InstalledDesktopApp("WPS PDF", "wpspdf.exe"),
    InstalledDesktopApp("WPS文字", "wps.exe"),
    InstalledDesktopApp("WPS演示", "wpp.exe"),
    InstalledDesktopApp("WPS表格", "et.exe"),
)

private fun loadSavedDesktopApps(prefs: android.content.SharedPreferences, key: String): List<InstalledDesktopApp> {
    val raw = prefs.getString(key, null) ?: return emptyList()
    return runCatching {
        val arr = JSONArray(raw)
        val list = mutableListOf<InstalledDesktopApp>()
        for (i in 0 until arr.length()) {
            val o = arr.optJSONObject(i) ?: continue
            val name = o.optString("name", "")
            val target = o.optString("target", "")
            val icon = o.optString("icon", "")
            if (name.isNotBlank() && target.isNotBlank()) {
                list.add(InstalledDesktopApp(name, target, icon))
            }
        }
        list
    }.getOrDefault(emptyList())
}

private fun saveDesktopApps(prefs: android.content.SharedPreferences, key: String, apps: List<InstalledDesktopApp>) {
    val arr = JSONArray()
    apps.forEach { app ->
        arr.put(
            JSONObject()
                .put("name", app.name)
                .put("target", app.target)
                .put("icon", app.icon)
        )
    }
    prefs.edit().putString(key, arr.toString()).apply()
}

@Composable
private fun DesktopAppIconView(app: InstalledDesktopApp, sizeDp: Int) {
    val bitmap = remember(app.icon) {
        if (app.icon.isBlank()) null
        else runCatching {
            val clean = app.icon.substringAfter("base64,", app.icon)
            val bytes = Base64.decode(clean, Base64.DEFAULT)
            BitmapFactory.decodeByteArray(bytes, 0, bytes.size)?.asImageBitmap()
        }.getOrNull()
    }
    if (bitmap != null) {
        Image(
            bitmap = bitmap,
            contentDescription = app.name,
            contentScale = ContentScale.Fit,
            modifier = Modifier
                .size(sizeDp.dp)
                .clip(RoundedCornerShape((sizeDp * 0.22f).dp))
        )
    } else {
        val accent = remember(app.name) {
            val n = app.name.lowercase()
            when {
                n.contains("everything") -> Color(0xFFF59E0B)
                n.contains("firefox") -> Color(0xFFEA580C)
                n.contains("chrome") -> Color(0xFF2563EB)
                n.contains("edge") -> Color(0xFF0EA5E9)
                n.contains("obs") -> Color(0xFF1F2937)
                n.contains("tailscale") -> Color(0xFF111827)
                n.contains("visual studio") -> Color(0xFF7C3AED)
                n.contains("pdf") -> Color(0xFFDC2626)
                n.contains("文字") -> Color(0xFF2563EB)
                n.contains("演示") -> Color(0xFFEA580C)
                n.contains("表格") -> Color(0xFF16A34A)
                else -> BrandBlue
            }
        }
        Box(
            modifier = Modifier
                .size(sizeDp.dp)
                .clip(RoundedCornerShape((sizeDp * 0.24f).dp))
                .background(accent),
            contentAlignment = Alignment.Center
        ) {
            Text(
                text = app.name.trim().take(1).uppercase().ifBlank { "A" },
                color = Color.White,
                fontSize = (sizeDp * 0.46f).sp,
                fontWeight = FontWeight.Bold
            )
        }
    }
}

private data class RecentConnectionItem(
    val targetId: String,
    val name: String,
    val connectedAt: Long,
)

private fun loadRecentConnections(context: Context): List<RecentConnectionItem> {
    val prefs = context.getSharedPreferences("qlink_recent_connections", Context.MODE_PRIVATE)
    val raw = prefs.getString("items", null) ?: return emptyList()
    return runCatching {
        val arr = JSONArray(raw)
        val out = mutableListOf<RecentConnectionItem>()
        for (i in 0 until arr.length()) {
            val o = arr.optJSONObject(i) ?: continue
            val tid = o.optString("targetId", "")
            val name = o.optString("name", tid)
            val ts = o.optLong("connectedAt", 0L)
            if (tid.isNotBlank()) out.add(RecentConnectionItem(tid, name, ts))
        }
        out
    }.getOrDefault(emptyList())
}

private fun recordRecentConnection(context: Context, targetId: String, name: String) {
    val cleanId = targetId.trim()
    if (cleanId.isEmpty()) return
    val current = loadRecentConnections(context).filterNot { it.targetId == cleanId }
    val updated = (listOf(RecentConnectionItem(cleanId, name.ifBlank { cleanId }, System.currentTimeMillis())) + current).take(20)
    saveRecentConnections(context, updated)
}

private fun removeRecentConnection(context: Context, targetId: String) {
    val updated = loadRecentConnections(context).filterNot { it.targetId == targetId }
    saveRecentConnections(context, updated)
}

private fun saveRecentConnections(context: Context, items: List<RecentConnectionItem>) {
    val arr = JSONArray()
    items.forEach { item ->
        arr.put(
            JSONObject()
                .put("targetId", item.targetId)
                .put("name", item.name)
                .put("connectedAt", item.connectedAt)
        )
    }
    context.getSharedPreferences("qlink_recent_connections", Context.MODE_PRIVATE)
        .edit()
        .putString("items", arr.toString())
        .apply()
}

@Composable
private fun LegalDocumentDialog(
    kind: String,
    onSwitch: () -> Unit,
    onDismiss: () -> Unit,
    onAgree: () -> Unit,
) {
    val isTerms = kind == "terms"
    val sections = if (isTerms) {
        listOf(
            "导言与重要提示" to "欢迎使用轻连 Qlink 软件及服务。请在使用前仔细阅读本协议全部内容，重点关注合法授权边界、账号安全与免责提示。如您未满 18 周岁，请在法定监护人陪同下阅读。",
            "一、协议范围与生效" to "本协议是您与轻连 Qlink 团队（官方站点：https://qlinkapp.top）之间就下载、注册、登录及使用轻连 Qlink 软件与相关网络服务订立的协议。勾选同意或实际使用本服务，即视为您接受本协议及《轻连 Qlink 隐私保护指引》。",
            "二、关于本服务" to "本服务提供跨平台低延迟远程桌面音视频传输、键鼠触控与手柄输入、文件传输、远程终端与端口转发。连接遵循直连优先策略，复杂网络下可按需通过中继节点协助连通。",
            "三、账号安全与设备密钥" to "请妥善保管账号密码、验证码、协助码及设备授权凭证。每台设备在本地独立生成 Ed25519 非对称密钥对，私钥仅存本地且不上传服务器，用于双向身份核验。",
            "四、合法授权与行为规范" to "您承诺仅在本人合法拥有或已取得设备合法使用人明确同意的设备上启用被控与发起远控。严禁用于未经授权的入侵控制、信息窃取、恶意程序传播或违反国家法律法规的行为。",
            "五、会话安全与风险提示" to "远程会话采用端到端加密机制，服务器不解密、不录制、不留存屏幕画面、音频或剪贴板明文。执行远程关机、重启或终端命令前请确认远端重要文件已保存。",
            "六、开源声明、注销与管辖" to "核心代码遵循 MIT 开源协议，禁止冒用官方名义分发篡改安装包。您可随时解绑设备或通过官网服务通道申请注销账号（15 个工作日内处理完毕）。本协议适用中华人民共和国法律。",
        )
    } else {
        listOf(
            "隐私保护摘要" to "轻连 Qlink 团队遵循合法、正当、必要和诚信原则，仅收集实现远程连接与账号服务所必需的最少信息，不接入任何第三方商业广告或行为画像 SDK。",
            "一、我们收集和使用的信息" to "1. 账号鉴权：仅收集电子邮箱及单向加盐哈希后的密码摘要（不存明文密码）。\n2. 设备与连接协商：仅处理设备唯一标识、Ed25519 公钥指纹、设备备注、系统基础参数及临时网络候选地址（协商结束后即从内存清除）。\n3. 会话内容零留存：屏幕视频、系统音频、麦克风语音、剪贴板、文件与终端数据均端到端加密传输，服务器不留存明文。\n4. 本地诊断日志：脱敏诊断日志仅存本机，绝不后台静默上传。",
            "二、Android 系统权限说明" to "• 网络与 Wi-Fi 状态：用于连接建立、局域网发现与切网恢复。\n• 相机权限：仅扫码登录或快捷连接时按需申请。\n• 麦克风权限：仅主动开启远程语音时按需申请。\n• 存储与安装权限：仅用于文件传输及确认升级官方新版安装包。\n• 振动权限：用于手势反馈与游戏手柄震动。上述权限均可随时在系统设置中撤回。",
            "三、信息存储、安全与基础设施" to "账号基础数据依法存储于中国境内服务器，Android 本地会话凭证存于应用私有沙盒。必要云基础设施仅提供打洞协商、轻量信令、受限网络无状态密文中继与安装包分发，不接触会话明文。",
            "四、您的权利与未成年人保护" to "依据《个人信息保护法》，您享有查询、更正、解绑设备、撤回权限及彻底注销账号的权利。如需注销账号或隐私咨询，可通过官网（https://qlinkapp.top）服务通道联系我们，我们将在 15 个工作日内办结。未满 18 周岁请在监护人同意与指导下使用。",
        )
    }
    AlertDialog(
        onDismissRequest = onDismiss,
        containerColor = Color.White,
        title = {
            Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
                Text(
                    if (isTerms) "轻连 Qlink 软件许可及服务协议" else "轻连 Qlink 隐私保护指引",
                    fontSize = 16.sp,
                    fontWeight = FontWeight.Bold,
                    color = TextPrimary,
                )
                Text(
                    "更新日期：2026 年 12 月 9 日 · 轻连 Qlink 团队",
                    fontSize = 11.sp,
                    color = TextSecondary,
                )
            }
        },
        text = {
            Column(
                modifier = Modifier
                    .heightIn(max = 360.dp)
                    .verticalScroll(rememberScrollState()),
                verticalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                sections.forEach { (heading, body) ->
                    Text(heading, fontSize = 13.sp, fontWeight = FontWeight.SemiBold, color = TextPrimary)
                    Text(body, fontSize = 12.sp, lineHeight = 18.sp, color = TextSecondary)
                }
            }
        },
        dismissButton = {
            TextButton(onClick = onSwitch) {
                Text(if (isTerms) "查看隐私指引" else "查看用户协议", color = BrandBlue)
            }
        },
        confirmButton = {
            TextButton(onClick = onAgree) {
                Text("我已阅读并同意", color = BrandBlue, fontWeight = FontWeight.SemiBold)
            }
        },
    )
}
