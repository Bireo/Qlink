package io.qlink.viewer

import org.junit.Assert.*
import org.junit.Test

class DefaultNetworkStateTest {
    private val state = DefaultNetworkState<String>()

    private fun startWifi() {
        assertNull(state.available("wifi")!!.timer)
        val initial = state.capabilities("wifi", false, true, true)!!
        assertEquals(false, initial.cellular)
        assertNull(initial.timer)
    }

    @Test fun initialDeliveryAndRepeatsDoNotReconnect() {
        startWifi()
        assertNull(state.available("wifi"))
        assertNull(state.capabilities("wifi", false, true, true))
    }

    @Test fun firstUsableRouteAfterOfflineStartNotifiesOnce() {
        val offline = DefaultNetworkState<String>(initiallyOffline = true)
        assertNull(offline.available("mobile")!!.timer)
        val recovery = offline.capabilities("mobile", true, true, true)!!.timer!!
        assertEquals(220L, recovery.delayMs)
        assertTrue(offline.consume(recovery))
        assertFalse(offline.consume(recovery))
        assertNull(offline.capabilities("mobile", true, true, true))
    }

    @Test fun initialRouteWithoutInternetCanRecoverWithSameId() {
        state.available("wifi")
        assertNull(state.capabilities("wifi", false, false, false)!!.timer)
        assertNull(state.capabilities("wifi", false, false, false))
        val fallback = state.capabilities("wifi", false, true, false)!!.timer!!
        val recovery = state.capabilities("wifi", false, true, true)!!.timer!!
        assertFalse(state.consume(fallback))
        assertTrue(state.consume(recovery))
        assertNull(state.capabilities("wifi", false, true, true))
    }

    @Test fun lateLossOrCapabilitiesCannotDisplaceReplacement() {
        startWifi()
        state.available("mobile")
        val update = state.capabilities("mobile", true, true, true)!!
        assertEquals(true, update.cellular)
        val timer = update.timer!!
        assertEquals(220L, timer.delayMs)
        assertNull(state.lost("wifi"))
        assertNull(state.capabilities("wifi", false, true, true))
        assertTrue(state.consume(timer))
        assertFalse(state.consume(timer))
    }

    @Test fun validationSupersedesFallbackAndRepeatsKeepTheOriginalTimer() {
        startWifi()
        state.available("mobile")
        val fallback = state.capabilities("mobile", true, true, false)!!.timer!!
        assertEquals(1_600L, fallback.delayMs)
        assertNull(state.capabilities("mobile", true, true, false))
        val fast = state.capabilities("mobile", true, true, true)!!.timer!!
        assertFalse(state.consume(fallback))
        assertTrue(state.consume(fast))
    }

    @Test fun fallbackAndLaterValidationNotifyOnlyOnce() {
        startWifi()
        state.available("next")
        val timer = state.capabilities("next", false, true, false)!!.timer!!
        assertTrue(state.consume(timer))
        assertNull(state.capabilities("next", false, true, true)!!.timer)
    }

    @Test fun offlineAndLostCancelTimersAndRecoverySignalsOnce() {
        startWifi()
        state.available("mobile")
        val first = state.capabilities("mobile", true, true, true)!!.timer!!
        assertNull(state.capabilities("mobile", true, false, false)!!.timer)
        assertFalse(state.consume(first))
        val second = state.capabilities("mobile", true, true, true)!!.timer!!
        state.lost("mobile")
        assertFalse(state.consume(second))
        assertNull(state.capabilities("mobile", true, true, true))
        state.available("wifi")
        assertTrue(state.consume(state.capabilities("wifi", false, true, true)!!.timer!!))
    }

    @Test fun thirdNetworkInvalidatesSecondEvenForIdenticalTransport() {
        startWifi()
        state.available("next")
        val second = state.capabilities("next", false, true, true)!!.timer!!
        state.available("third")
        assertFalse(state.consume(second))
        val third = state.capabilities("third", false, true, true)!!.timer!!
        assertTrue(state.consume(third))
    }

    @Test fun revalidationAndTransportChangeOnSameNetwork() {
        startWifi()
        val pending = state.capabilities("wifi", false, true, false)!!.timer!!
        val validated = state.capabilities("wifi", false, true, true)!!.timer!!
        assertFalse(state.consume(pending))
        assertTrue(state.consume(validated))
        val cellular = state.capabilities("wifi", true, true, true)!!
        assertEquals(true, cellular.cellular)
        assertTrue(state.consume(cellular.timer!!))
    }
}
