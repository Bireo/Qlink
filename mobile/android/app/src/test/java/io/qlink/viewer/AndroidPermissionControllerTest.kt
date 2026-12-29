package io.qlink.viewer

import android.Manifest
import android.app.AppOpsManager
import android.content.pm.ServiceInfo
import android.os.Build
import io.qlink.viewer.remote.MAX_CLIPBOARD_UTF8_BYTES
import io.qlink.viewer.remote.exceedsClipboardUtf8Cap
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class AndroidPermissionControllerTest {

    private class InMemoryPermissionAskedStore : PermissionAskedStore {
        private val asked = HashSet<String>()
        override fun wasAsked(key: String): Boolean = key in asked
        override fun markAsked(key: String) {
            asked.add(key)
        }
        override fun clearAsked(key: String) {
            asked.remove(key)
        }
    }

    @Test
    fun runtimeStateMachine_tracksFullPermissionLifecycle() {
        val store = InMemoryPermissionAskedStore()
        val machine = PermissionStateMachine(store)
        val perm = Manifest.permission.RECORD_AUDIO

        // 1. Fresh install -> NOT_REQUESTED
        assertEquals(
            PermissionState.NOT_REQUESTED,
            machine.evaluateRuntime(perm, isGranted = false, shouldShowRationale = false),
        )

        // 2. Requested once and user denied -> system sets shouldShowRationale=true -> DENIED_CAN_ASK
        machine.markRequested(perm)
        assertEquals(
            PermissionState.DENIED_CAN_ASK,
            machine.evaluateRuntime(perm, isGranted = false, shouldShowRationale = true),
        )

        // 3. Denied again / "Don't ask again" -> shouldShowRationale=false + askedBefore=true -> PERMANENTLY_DENIED
        assertEquals(
            PermissionState.PERMANENTLY_DENIED,
            machine.evaluateRuntime(perm, isGranted = false, shouldShowRationale = false),
        )

        // 4. Granted from system Settings -> GRANTED
        assertEquals(
            PermissionState.GRANTED,
            machine.evaluateRuntime(perm, isGranted = true, shouldShowRationale = false),
        )
    }

    @Test
    fun notifications_implicitlyGrantedBelowApi33AndRuntimeOnApi33Plus() {
        val machine = PermissionStateMachine(InMemoryPermissionAskedStore())

        // API 26..32: granted implicitly when system notifications are enabled
        assertEquals(
            PermissionState.GRANTED,
            machine.evaluateNotifications(
                sdkInt = Build.VERSION_CODES.S_V2,
                isPostNotificationsGranted = false,
                areNotificationsEnabled = true,
                shouldShowRationale = false,
            ),
        )
        assertEquals(
            PermissionState.PERMANENTLY_DENIED,
            machine.evaluateNotifications(
                sdkInt = Build.VERSION_CODES.S_V2,
                isPostNotificationsGranted = false,
                areNotificationsEnabled = false,
                shouldShowRationale = false,
            ),
        )

        // API 33+: follows POST_NOTIFICATIONS runtime state machine
        assertEquals(
            PermissionState.NOT_REQUESTED,
            machine.evaluateNotifications(
                sdkInt = Build.VERSION_CODES.TIRAMISU,
                isPostNotificationsGranted = false,
                areNotificationsEnabled = true,
                shouldShowRationale = false,
            ),
        )
        machine.markRequested(Manifest.permission.POST_NOTIFICATIONS)
        assertEquals(
            PermissionState.DENIED_CAN_ASK,
            machine.evaluateNotifications(
                sdkInt = Build.VERSION_CODES.TIRAMISU,
                isPostNotificationsGranted = false,
                areNotificationsEnabled = true,
                shouldShowRationale = true,
            ),
        )
        assertEquals(
            PermissionState.PERMANENTLY_DENIED,
            machine.evaluateNotifications(
                sdkInt = Build.VERSION_CODES.TIRAMISU,
                isPostNotificationsGranted = false,
                areNotificationsEnabled = true,
                shouldShowRationale = false,
            ),
        )
        assertEquals(
            PermissionState.GRANTED,
            machine.evaluateNotifications(
                sdkInt = Build.VERSION_CODES.TIRAMISU,
                isPostNotificationsGranted = true,
                areNotificationsEnabled = true,
                shouldShowRationale = false,
            ),
        )
    }

    @Test
    fun storage_api30PlusUsesAllFilesManagerAndApi26To29CombinesReadWriteRuntime() {
        val machine = PermissionStateMachine(InMemoryPermissionAskedStore())

        // API 30+: relies on Environment.isExternalStorageManager()
        assertEquals(
            PermissionState.NOT_REQUESTED,
            machine.evaluateStorage(
                sdkInt = Build.VERSION_CODES.R,
                isExternalStorageManager = false,
                readGranted = false,
                readShouldShowRationale = false,
                writeGranted = false,
                writeShouldShowRationale = false,
            ),
        )
        machine.markRequested(AndroidPermissionController.ALL_FILES_ASKED_KEY)
        assertEquals(
            PermissionState.DENIED_CAN_ASK,
            machine.evaluateStorage(
                sdkInt = Build.VERSION_CODES.R,
                isExternalStorageManager = false,
                readGranted = false,
                readShouldShowRationale = false,
                writeGranted = false,
                writeShouldShowRationale = false,
            ),
        )
        assertEquals(
            PermissionState.GRANTED,
            machine.evaluateStorage(
                sdkInt = Build.VERSION_CODES.R,
                isExternalStorageManager = true,
                readGranted = false,
                readShouldShowRationale = false,
                writeGranted = false,
                writeShouldShowRationale = false,
            ),
        )

        // API 26..29: combines READ_EXTERNAL_STORAGE + WRITE_EXTERNAL_STORAGE
        assertEquals(
            PermissionState.NOT_REQUESTED,
            machine.evaluateStorage(
                sdkInt = Build.VERSION_CODES.Q,
                isExternalStorageManager = false,
                readGranted = false,
                readShouldShowRationale = false,
                writeGranted = false,
                writeShouldShowRationale = false,
            ),
        )
        machine.markRequested(Manifest.permission.READ_EXTERNAL_STORAGE)
        machine.markRequested(Manifest.permission.WRITE_EXTERNAL_STORAGE)
        assertEquals(
            PermissionState.DENIED_CAN_ASK,
            machine.evaluateStorage(
                sdkInt = Build.VERSION_CODES.Q,
                isExternalStorageManager = false,
                readGranted = true,
                readShouldShowRationale = false,
                writeGranted = false,
                writeShouldShowRationale = true,
            ),
        )
        assertEquals(
            PermissionState.PERMANENTLY_DENIED,
            machine.evaluateStorage(
                sdkInt = Build.VERSION_CODES.Q,
                isExternalStorageManager = false,
                readGranted = true,
                readShouldShowRationale = false,
                writeGranted = false,
                writeShouldShowRationale = false,
            ),
        )
        assertEquals(
            PermissionState.GRANTED,
            machine.evaluateStorage(
                sdkInt = Build.VERSION_CODES.Q,
                isExternalStorageManager = false,
                readGranted = true,
                readShouldShowRationale = false,
                writeGranted = true,
                writeShouldShowRationale = false,
            ),
        )
    }

    @Test
    fun keepAliveFgsType_guardsMicrophoneBehindRecordAudioPermissionOnApi30Plus() {
        assertEquals(
            ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE,
            resolveKeepAliveForegroundServiceType(
                sdkInt = Build.VERSION_CODES.UPSIDE_DOWN_CAKE,
                micActive = true,
                micPermissionGranted = true,
            ),
        )
        // Missing RECORD_AUDIO must fall back cleanly to CONNECTED_DEVICE so Android 14+ never throws SecurityException
        assertEquals(
            ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE,
            resolveKeepAliveForegroundServiceType(
                sdkInt = Build.VERSION_CODES.UPSIDE_DOWN_CAKE,
                micActive = true,
                micPermissionGranted = false,
            ),
        )
        // Mic off uses CONNECTED_DEVICE
        assertEquals(
            ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE,
            resolveKeepAliveForegroundServiceType(
                sdkInt = Build.VERSION_CODES.UPSIDE_DOWN_CAKE,
                micActive = false,
                micPermissionGranted = true,
            ),
        )
        // API 28 and below uses 0
        assertEquals(
            0,
            resolveKeepAliveForegroundServiceType(
                sdkInt = Build.VERSION_CODES.P,
                micActive = true,
                micPermissionGranted = true,
            ),
        )
    }

    @Test
    fun pipAppOpMode_treatsAllowedAndDefaultAsAllowed() {
        assertTrue(isPipAppOpModeAllowed(AppOpsManager.MODE_ALLOWED))
        assertTrue(isPipAppOpModeAllowed(AppOpsManager.MODE_DEFAULT))
        assertFalse(isPipAppOpModeAllowed(AppOpsManager.MODE_IGNORED))
        assertFalse(isPipAppOpModeAllowed(AppOpsManager.MODE_ERRORED))
    }

    @Test
    fun clipboardUtf8Cap_enforces128KiBByteLimitForAsciiAndMultibyte() {
        assertFalse(exceedsClipboardUtf8Cap("a".repeat(MAX_CLIPBOARD_UTF8_BYTES)))
        assertTrue(exceedsClipboardUtf8Cap("a".repeat(MAX_CLIPBOARD_UTF8_BYTES + 1)))
        // Each CJK char is 3 UTF-8 bytes: 43_690 * 3 = 131_070 <= 131_072; 43_691 * 3 = 131_073 > 131_072
        assertFalse(exceedsClipboardUtf8Cap("中".repeat(MAX_CLIPBOARD_UTF8_BYTES / 3)))
        assertTrue(exceedsClipboardUtf8Cap("中".repeat(MAX_CLIPBOARD_UTF8_BYTES / 3 + 1)))
    }
}
