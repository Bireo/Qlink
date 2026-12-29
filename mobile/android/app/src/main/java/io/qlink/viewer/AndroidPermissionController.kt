package io.qlink.viewer

import android.Manifest
import android.app.Activity
import android.app.AppOpsManager
import android.content.Context
import android.content.ContextWrapper
import android.content.Intent
import android.content.SharedPreferences
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.os.Environment
import android.os.PowerManager
import android.os.Process
import android.os.SystemClock
import android.provider.Settings
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.core.app.ActivityCompat
import androidx.core.app.NotificationManagerCompat
import androidx.core.content.ContextCompat
import io.qlink.viewer.remote.RemoteSessionController

internal fun isPipAppOpModeAllowed(mode: Int): Boolean =
    mode == AppOpsManager.MODE_ALLOWED || mode == AppOpsManager.MODE_DEFAULT

enum class PermissionState(val badgeLabel: String) {
    GRANTED("已授权"),
    NOT_REQUESTED("未请求"),
    DENIED_CAN_ASK("已拒绝"),
    PERMANENTLY_DENIED("已拒绝"),
}

data class PermissionSnapshot(
    val microphone: PermissionState = PermissionState.NOT_REQUESTED,
    val camera: PermissionState = PermissionState.NOT_REQUESTED,
    val notifications: PermissionState = PermissionState.GRANTED,
    val storage: PermissionState = PermissionState.NOT_REQUESTED,
    val batteryOptimizationIgnored: Boolean = false,
    val pipSupported: Boolean = false,
    val pipAllowed: Boolean = false,
) {
    val isMicrophoneGranted: Boolean get() = microphone == PermissionState.GRANTED
    val isCameraGranted: Boolean get() = camera == PermissionState.GRANTED
    val isNotificationsGranted: Boolean get() = notifications == PermissionState.GRANTED
    val isStorageGranted: Boolean get() = storage == PermissionState.GRANTED
}

interface PermissionAskedStore {
    fun wasAsked(key: String): Boolean
    fun markAsked(key: String)
    fun clearAsked(key: String)
}

class SharedPreferencesPermissionAskedStore(
    private val prefs: SharedPreferences,
) : PermissionAskedStore {
    override fun wasAsked(key: String): Boolean = prefs.getBoolean("asked_$key", false)

    override fun markAsked(key: String) {
        prefs.edit().putBoolean("asked_$key", true).apply()
    }

    override fun clearAsked(key: String) {
        prefs.edit().remove("asked_$key").apply()
    }
}

internal fun resolveRuntimePermissionState(
    isGranted: Boolean,
    askedBefore: Boolean,
    shouldShowRationale: Boolean,
): PermissionState = when {
    isGranted -> PermissionState.GRANTED
    shouldShowRationale -> PermissionState.DENIED_CAN_ASK
    askedBefore -> PermissionState.PERMANENTLY_DENIED
    else -> PermissionState.NOT_REQUESTED
}

internal fun combinePermissionStates(vararg states: PermissionState): PermissionState {
    if (states.isEmpty()) return PermissionState.NOT_REQUESTED
    if (states.all { it == PermissionState.GRANTED }) return PermissionState.GRANTED
    if (states.any { it == PermissionState.PERMANENTLY_DENIED }) return PermissionState.PERMANENTLY_DENIED
    if (states.any { it == PermissionState.DENIED_CAN_ASK }) return PermissionState.DENIED_CAN_ASK
    return PermissionState.NOT_REQUESTED
}

class PermissionStateMachine(
    private val store: PermissionAskedStore,
) {
    fun markRequested(key: String) {
        store.markAsked(key)
    }

    fun evaluateRuntime(
        permission: String,
        isGranted: Boolean,
        shouldShowRationale: Boolean,
    ): PermissionState {
        return resolveRuntimePermissionState(
            isGranted = isGranted,
            askedBefore = store.wasAsked(permission),
            shouldShowRationale = shouldShowRationale,
        )
    }

    fun evaluateNotifications(
        sdkInt: Int,
        isPostNotificationsGranted: Boolean,
        areNotificationsEnabled: Boolean = true,
        shouldShowRationale: Boolean = false,
    ): PermissionState {
        if (sdkInt < Build.VERSION_CODES.TIRAMISU) {
            return if (areNotificationsEnabled) PermissionState.GRANTED else PermissionState.PERMANENTLY_DENIED
        }
        return evaluateRuntime(
            permission = Manifest.permission.POST_NOTIFICATIONS,
            isGranted = isPostNotificationsGranted,
            shouldShowRationale = shouldShowRationale,
        )
    }

    fun evaluateStorage(
        sdkInt: Int,
        isExternalStorageManager: Boolean,
        readGranted: Boolean,
        readShouldShowRationale: Boolean,
        writeGranted: Boolean,
        writeShouldShowRationale: Boolean,
    ): PermissionState {
        if (sdkInt >= Build.VERSION_CODES.R) {
            return when {
                isExternalStorageManager -> PermissionState.GRANTED
                store.wasAsked(AndroidPermissionController.ALL_FILES_ASKED_KEY) -> PermissionState.DENIED_CAN_ASK
                else -> PermissionState.NOT_REQUESTED
            }
        }
        val readState = evaluateRuntime(
            permission = Manifest.permission.READ_EXTERNAL_STORAGE,
            isGranted = readGranted,
            shouldShowRationale = readShouldShowRationale,
        )
        val writeState = evaluateRuntime(
            permission = Manifest.permission.WRITE_EXTERNAL_STORAGE,
            isGranted = writeGranted,
            shouldShowRationale = writeShouldShowRationale,
        )
        return combinePermissionStates(readState, writeState)
    }
}

/**
 * Unified Android runtime permission & keep-alive state controller.
 *
 * Tracks Microphone, Camera, Notifications, Storage (API 30+ All Files & API 26–29 legacy storage),
 * Battery Optimization, and Picture-in-Picture, and automatically extends
 * [RemoteSessionController.suppressBackgroundDisconnectUntilMs] whenever system permission dialogs
 * or Settings screens are opened during an active remote session.
 */
class AndroidPermissionController(context: Context) {
    private val appContext = context.applicationContext
    private val prefs = appContext.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
    private val stateMachine = PermissionStateMachine(SharedPreferencesPermissionAskedStore(prefs))

    var snapshot by mutableStateOf(PermissionSnapshot())
        private set

    init {
        refresh(findActivity(context))
    }

    fun refresh(activity: Activity? = null): PermissionSnapshot {
        val next = PermissionSnapshot(
            microphone = getMicrophoneState(activity),
            camera = getCameraState(activity),
            notifications = getNotificationState(activity),
            storage = getStorageState(activity),
            batteryOptimizationIgnored = isIgnoringBatteryOptimizations(),
            pipSupported = isPipSupported(),
            pipAllowed = isPipAllowed(),
        )
        snapshot = next
        return next
    }

    fun getMicrophoneState(activity: Activity? = null): PermissionState =
        evaluateAndroidRuntime(activity, Manifest.permission.RECORD_AUDIO)

    fun getCameraState(activity: Activity? = null): PermissionState =
        evaluateAndroidRuntime(activity, Manifest.permission.CAMERA)

    fun getNotificationState(activity: Activity? = null): PermissionState {
        val enabled = runCatching {
            NotificationManagerCompat.from(appContext).areNotificationsEnabled()
        }.getOrDefault(true)
        val postGranted = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            isPermissionGranted(Manifest.permission.POST_NOTIFICATIONS)
        } else {
            true
        }
        val rationale = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            shouldShowRationale(activity, Manifest.permission.POST_NOTIFICATIONS)
        } else {
            false
        }
        return stateMachine.evaluateNotifications(
            sdkInt = Build.VERSION.SDK_INT,
            isPostNotificationsGranted = postGranted,
            areNotificationsEnabled = enabled,
            shouldShowRationale = rationale,
        )
    }

    fun getStorageState(activity: Activity? = null): PermissionState {
        val isManager = Build.VERSION.SDK_INT >= Build.VERSION_CODES.R &&
            runCatching { Environment.isExternalStorageManager() }.getOrDefault(false)
        val readGranted = isPermissionGranted(Manifest.permission.READ_EXTERNAL_STORAGE)
        val writeGranted = isPermissionGranted(Manifest.permission.WRITE_EXTERNAL_STORAGE)
        return stateMachine.evaluateStorage(
            sdkInt = Build.VERSION.SDK_INT,
            isExternalStorageManager = isManager,
            readGranted = readGranted,
            readShouldShowRationale = shouldShowRationale(activity, Manifest.permission.READ_EXTERNAL_STORAGE),
            writeGranted = writeGranted,
            writeShouldShowRationale = shouldShowRationale(activity, Manifest.permission.WRITE_EXTERNAL_STORAGE),
        )
    }

    fun isIgnoringBatteryOptimizations(): Boolean = runCatching {
        val pm = appContext.getSystemService(Context.POWER_SERVICE) as? PowerManager
        pm?.isIgnoringBatteryOptimizations(appContext.packageName) == true
    }.getOrDefault(false)

    fun isPipSupported(): Boolean = runCatching {
        appContext.packageManager.hasSystemFeature(PackageManager.FEATURE_PICTURE_IN_PICTURE)
    }.getOrDefault(false)

    fun isPipAllowed(): Boolean {
        if (!isPipSupported()) return false
        return runCatching {
            val appOps = appContext.getSystemService(Context.APP_OPS_SERVICE) as? AppOpsManager
                ?: return@runCatching true
            val mode = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                appOps.unsafeCheckOpNoThrow(
                    OPSTR_PICTURE_IN_PICTURE,
                    Process.myUid(),
                    appContext.packageName,
                )
            } else {
                @Suppress("DEPRECATION")
                appOps.checkOpNoThrow(
                    OPSTR_PICTURE_IN_PICTURE,
                    Process.myUid(),
                    appContext.packageName,
                )
            }
            isPipAppOpModeAllowed(mode)
        }.getOrDefault(true)
    }

    fun extendBackgroundDisconnectLease(
        controller: RemoteSessionController?,
        durationMs: Long = DEFAULT_PERMISSION_LEASE_MS,
    ) {
        val target = controller ?: return
        val deadline = SystemClock.elapsedRealtime() + durationMs
        if (deadline > target.suppressBackgroundDisconnectUntilMs) {
            target.suppressBackgroundDisconnectUntilMs = deadline
        }
    }

    fun settleBackgroundDisconnectLease(
        controller: RemoteSessionController?,
        graceMs: Long = SETTLE_LEASE_MS,
    ) {
        val target = controller ?: return
        target.suppressBackgroundDisconnectUntilMs = SystemClock.elapsedRealtime() + graceMs
    }

    fun preparePermissionRequest(
        permission: String,
        controller: RemoteSessionController? = null,
    ) {
        val _unused = permission
        extendBackgroundDisconnectLease(controller)
    }

    fun preparePermissionRequests(
        permissions: Array<String>,
        controller: RemoteSessionController? = null,
    ) {
        val _unused = permissions
        extendBackgroundDisconnectLease(controller)
    }

    fun onPermissionResult(
        activity: Activity?,
        permission: String,
        granted: Boolean,
        controller: RemoteSessionController? = null,
    ): PermissionState {
        if (!granted) {
            stateMachine.markRequested(permission)
        }
        settleBackgroundDisconnectLease(controller)
        val refreshed = refresh(activity)
        return when (permission) {
            Manifest.permission.RECORD_AUDIO -> refreshed.microphone
            Manifest.permission.CAMERA -> refreshed.camera
            Manifest.permission.POST_NOTIFICATIONS -> refreshed.notifications
            Manifest.permission.READ_EXTERNAL_STORAGE,
            Manifest.permission.WRITE_EXTERNAL_STORAGE -> refreshed.storage
            else -> evaluateAndroidRuntime(activity, permission)
        }.let { state ->
            if (granted) PermissionState.GRANTED else state
        }
    }

    fun onMultiplePermissionsResult(
        activity: Activity?,
        controller: RemoteSessionController? = null,
        results: Map<String, Boolean> = emptyMap(),
    ): PermissionSnapshot {
        for ((perm, granted) in results) {
            if (!granted) stateMachine.markRequested(perm)
        }
        settleBackgroundDisconnectLease(controller)
        return refresh(activity)
    }

    fun openAppDetailsSettings(
        context: Context,
        controller: RemoteSessionController? = null,
    ): Boolean {
        extendBackgroundDisconnectLease(controller)
        val intent = Intent(
            Settings.ACTION_APPLICATION_DETAILS_SETTINGS,
            Uri.fromParts("package", appContext.packageName, null),
        )
        return launchIntent(context, intent)
    }

    fun openAllFilesAccessSettings(
        context: Context,
        controller: RemoteSessionController? = null,
    ): Boolean {
        stateMachine.markRequested(ALL_FILES_ASKED_KEY)
        extendBackgroundDisconnectLease(controller)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            val appIntent = Intent(
                Settings.ACTION_MANAGE_APP_ALL_FILES_ACCESS_PERMISSION,
                Uri.parse("package:${appContext.packageName}"),
            )
            if (launchIntent(context, appIntent)) return true
            val allIntent = Intent(Settings.ACTION_MANAGE_ALL_FILES_ACCESS_PERMISSION)
            if (launchIntent(context, allIntent)) return true
        }
        return openAppDetailsSettings(context, controller)
    }

    fun openNotificationSettings(
        context: Context,
        controller: RemoteSessionController? = null,
    ): Boolean {
        extendBackgroundDisconnectLease(controller)
        val intent = Intent(Settings.ACTION_APP_NOTIFICATION_SETTINGS).apply {
            putExtra(Settings.EXTRA_APP_PACKAGE, appContext.packageName)
        }
        return launchIntent(context, intent) || openAppDetailsSettings(context, controller)
    }

    fun openBatteryOptimizationSettings(
        context: Context,
        controller: RemoteSessionController? = null,
    ): Boolean {
        extendBackgroundDisconnectLease(controller)
        val intent = Intent(Settings.ACTION_IGNORE_BATTERY_OPTIMIZATION_SETTINGS)
        return launchIntent(context, intent) || openAppDetailsSettings(context, controller)
    }

    private fun evaluateAndroidRuntime(activity: Activity?, permission: String): PermissionState {
        val granted = isPermissionGranted(permission)
        val rationale = shouldShowRationale(activity, permission)
        return stateMachine.evaluateRuntime(
            permission = permission,
            isGranted = granted,
            shouldShowRationale = rationale,
        )
    }

    private fun isPermissionGranted(permission: String): Boolean =
        ContextCompat.checkSelfPermission(appContext, permission) == PackageManager.PERMISSION_GRANTED

    private fun shouldShowRationale(activity: Activity?, permission: String): Boolean =
        activity != null && runCatching {
            ActivityCompat.shouldShowRequestPermissionRationale(activity, permission)
        }.getOrDefault(false)

    private fun launchIntent(context: Context, intent: Intent): Boolean {
        return runCatching {
            if (context !is Activity) {
                intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            }
            context.startActivity(intent)
            true
        }.getOrDefault(false)
    }

    companion object {
        private const val PREFS_NAME = "qlink_permission_state_v1"
        private const val OPSTR_PICTURE_IN_PICTURE = "android:picture_in_picture"
        const val ALL_FILES_ASKED_KEY = "special_all_files_access"
        const val DEFAULT_PERMISSION_LEASE_MS = 60_000L
        const val SETTLE_LEASE_MS = 3_000L

        val LEGACY_STORAGE_PERMISSIONS: Array<String> = arrayOf(
            Manifest.permission.READ_EXTERNAL_STORAGE,
            Manifest.permission.WRITE_EXTERNAL_STORAGE,
        )

        fun findActivity(context: Context): Activity? {
            var current: Context? = context
            while (current is ContextWrapper) {
                if (current is Activity) return current
                current = current.baseContext
            }
            return null
        }
    }
}
