package io.qlink.viewer

import io.qlink.viewer.host.MobileHostCaps
import io.qlink.viewer.remote.MobileOrientationLock
import io.qlink.viewer.remote.RemoteTargetProfile
import io.qlink.viewer.remote.TouchPointNorm
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class MobileRemoteAdapterTest {

    @Test
    fun capabilityFlagsMatchRustProtoBitmask() {
        assertEquals(1, MobileHostCaps.CAP_TOUCH_INJECT)
        assertEquals(2, MobileHostCaps.CAP_MOBILE_NAV)
        assertEquals(4, MobileHostCaps.CAP_AUDIO_CAPTURE)
        assertEquals(8, MobileHostCaps.CAP_ANNOTATION_OVERLAY)
        assertEquals(32, MobileHostCaps.CAP_EXTERNAL_HID)
    }

    @Test
    fun targetProfilesAndOrientationLocksCoverAllCases() {
        assertEquals(3, RemoteTargetProfile.entries.size)
        assertEquals(3, MobileOrientationLock.entries.size)
        val pt = TouchPointNorm(id = 1, x = 0.42f, y = 0.78f, pressure = 0.9f)
        assertTrue(pt.x in 0f..1f && pt.y in 0f..1f)
    }
}
