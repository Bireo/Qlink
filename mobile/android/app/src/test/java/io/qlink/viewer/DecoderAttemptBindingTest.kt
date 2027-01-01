package io.qlink.viewer

import org.junit.Assert.*
import org.junit.Test

class DecoderAttemptBindingTest {
    @Test
    fun inputFenceBindsPerAttemptAndRejectsStaleOrSameGenerationReconnects() {
        val fence = DecoderInputFence()
        // Unbound generation cannot mint an input stamp.
        assertNull(fence.stamp(1L))
        assertFalse(fence.valid(0L))

        fence.bind(1L)
        val gen1Attempt1 = fence.stamp(1L)!!
        assertTrue(fence.valid(gen1Attempt1))
        assertNull(fence.stamp(2L))

        // Rebinding the SAME generation (same surface reconnect) invalidates old queued frames!
        fence.bind(1L)
        val gen1Attempt2 = fence.stamp(1L)!!
        assertNotEquals(gen1Attempt1, gen1Attempt2)
        assertFalse(fence.valid(gen1Attempt1))
        assertTrue(fence.valid(gen1Attempt2))

        // Switching to a new generation invalidates previous generation's stamps and in-flight work.
        fence.bind(2L)
        val gen2Attempt = fence.stamp(2L)!!
        assertNull(fence.stamp(1L))
        assertFalse(fence.valid(gen1Attempt2))
        assertTrue(fence.valid(gen2Attempt))
    }
}
