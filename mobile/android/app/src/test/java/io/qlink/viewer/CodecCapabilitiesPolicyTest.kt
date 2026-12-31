package io.qlink.viewer

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/** No hardware, network, MediaCodec instance, or Android runtime required. */
class CodecCapabilitiesPolicyTest {
    @Test fun axisMaximaAreNotAValidPairWithoutDriverEvidence() {
        val checked = mutableListOf<Pair<Int, Int>>()
        val bounds = computeAdaptiveFormatBounds(1280, 720, PROFILE_HW_COMPAT, true, 4096, 4096) { w, h ->
            checked += w to h
            w * h <= 1920 * 1080
        }
        assertEquals(AdaptiveBounds(1920, 1080), bounds)
        assertEquals(listOf(3840 to 2160, 2560 to 1440, 1920 to 1080), checked)
    }

    @Test fun supportsRotatedAndNonstandardInputWithoutShrinkingIt() {
        assertEquals(AdaptiveBounds(1440, 2560),
            computeAdaptiveFormatBounds(1080, 1920, PROFILE_HW_LOW_LATENCY, true, 4096, 4096) { w, h ->
                w == 1440 && h == 2560
            })
        assertEquals(AdaptiveBounds(2100, 900),
            computeAdaptiveFormatBounds(2100, 900, PROFILE_HW_COMPAT, true, 3840, 2160) { w, h ->
                w == 2100 && h == 900
            })
    }

    @Test fun missingOrContradictoryCapsOmitOptionalHints() {
        assertNull(computeAdaptiveFormatBounds(1280, 720, PROFILE_HW_COMPAT, true, 0, 0) { _, _ -> true })
        assertNull(computeAdaptiveFormatBounds(1920, 1080, PROFILE_HW_COMPAT, true, 1280, 720) { _, _ -> true })
        assertNull(computeAdaptiveFormatBounds(1280, 720, PROFILE_HW_COMPAT, true, 3840, 2160) { _, _ -> false })
        assertNull(computeAdaptiveFormatBounds(1280, 720, PROFILE_SW_COMPAT, true, 3840, 2160) { _, _ -> true })
        assertNull(computeAdaptiveFormatBounds(1280, 720, PROFILE_HW_COMPAT, false, 3840, 2160) { _, _ -> true })
    }

    @Test fun errorOnOnePairDoesNotHideSupportedSmallerPair() {
        assertEquals(AdaptiveBounds(1920, 1080),
            computeAdaptiveFormatBounds(1920, 1080, PROFILE_HW_COMPAT, true, 3840, 2160) { w, h ->
                if (w > 1920) throw IllegalArgumentException()
                w == 1920 && h == 1080
            })
    }

    @Test fun softwareAndSecureCodecsNeverBecomeHardwareByVendorName() {
        for (name in listOf("c2.android.avc.decoder", "OMX.GOOGLE.h264.decoder",
            "c2.vendor.sw.avc", "c2.vendor.avc.secure", "c2.vendor.secure.avc")) {
            assertFalse(CodecCapabilityProbe.hardwareCandidateName(name, null, null))
        }
        assertFalse(CodecCapabilityProbe.hardwareCandidateName("vendor.avc", false, false))
        assertFalse(CodecCapabilityProbe.hardwareCandidateName("vendor.avc", true, true))
        assertTrue(CodecCapabilityProbe.hardwareCandidateName("vendor.avc", true, false))
        assertTrue(CodecCapabilityProbe.hardwareCandidateName("vendor.avc", null, null))
    }

    @Test fun knownSlowDisplayNeverRoundedUpToSixty() {
        assertEquals(30, CodecCapabilityProbe.displayRateCeiling(30))
        assertEquals(48, CodecCapabilityProbe.displayRateCeiling(48))
        assertEquals(60, CodecCapabilityProbe.displayRateCeiling(0))
        assertEquals(144, CodecCapabilityProbe.displayRateCeiling(144))
        assertEquals(165, CodecCapabilityProbe.displayRateCeiling(240))
    }
}
