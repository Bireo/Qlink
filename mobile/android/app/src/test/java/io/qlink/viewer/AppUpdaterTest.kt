package io.qlink.viewer

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertTrue
import org.junit.Test

class AppUpdaterTest {

    @Test
    fun compareVersionStrings_handlesSemverAndPrefix() {
        assertTrue(AppUpdater.compareVersionStrings("1.1.8", "1.1.7") > 0)
        assertTrue(AppUpdater.compareVersionStrings("v1.2.0", "1.1.9") > 0)
        assertTrue(AppUpdater.compareVersionStrings("1.1.7", "1.1.7") == 0)
        assertTrue(AppUpdater.compareVersionStrings("1.1.6", "1.1.7") < 0)
        assertTrue(AppUpdater.compareVersionStrings("2.0", "1.9.9") > 0)
        assertTrue(AppUpdater.compareVersionStrings("1.1.8-beta.1", "1.1.7") > 0)
        assertTrue(AppUpdater.compareVersionStrings("2.1.2-dev", "2.1.1-dev") > 0)
        assertTrue(AppUpdater.compareVersionStrings("2.1.2-dev2", "2.1.2-dev") > 0)
        assertEquals(0, AppUpdater.compareVersionStrings("2.1.2-dev", "2.1.2-dev"))
        assertTrue(AppUpdater.compareVersionStrings("2.1.2", "2.1.2-dev") > 0)
    }

    @Test
    fun isNewerVersion_respectsEmptyAndEqual() {
        assertFalse(AppUpdater.isNewerVersion("", "1.1.7"))
        assertFalse(AppUpdater.isNewerVersion("1.1.7", "1.1.7"))
        assertFalse(AppUpdater.isNewerVersion("1.1.6", "1.1.7"))
        assertTrue(AppUpdater.isNewerVersion("1.1.8", "1.1.7"))
    }

    @Test
    fun resolveAssetUrl_handlesAbsoluteRelativeAndFallback() {
        assertEquals(
            "https://dl.example.com/app.apk",
            AppUpdater.resolveAssetUrl("https://dl.example.com/app.apk", "https://hub.example.com", "1.2.0"),
        )
        assertEquals(
            "https://hub.example.com/downloads/Qlink.apk",
            AppUpdater.resolveAssetUrl("/downloads/Qlink.apk", "https://hub.example.com/", "1.2.0"),
        )
        assertEquals(
            "https://hub.example.com/downloads/Qlink-Android-1.2.0.apk",
            AppUpdater.resolveAssetUrl("", "https://hub.example.com", "1.2.0"),
        )
        // SEC-10: Plaintext http:// asset URLs must be rejected
        var rejectedHttp = false
        try {
            AppUpdater.resolveAssetUrl("http://evil.example.com/app.apk", "https://hub.example.com", "1.2.0")
        } catch (_: IllegalArgumentException) {
            rejectedHttp = true
        }
        assertTrue("HTTP update URL must be rejected", rejectedHttp)
    }

    @Test
    fun formatByteSize_formatsReadableUnits() {
        assertEquals("0 B", AppUpdater.formatByteSize(0))
        assertEquals("512 B", AppUpdater.formatByteSize(512))
        assertEquals("10 KB", AppUpdater.formatByteSize(10 * 1024))
        assertNotNull(AppUpdater.formatByteSize(15 * 1024 * 1024))
    }
}
