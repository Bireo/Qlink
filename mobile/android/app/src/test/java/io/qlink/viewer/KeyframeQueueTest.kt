package io.qlink.viewer

import org.junit.Assert.*
import org.junit.Test

class KeyframeQueueTest {
    @Test fun overflowInvalidatesDependentsAndFreshIdrReplacesStaleFrames() {
        val queue = KeyframeQueue<Int>(2)
        assertFalse(queue.offer(0, false))
        assertTrue(queue.offer(1, true))
        assertTrue(queue.offer(2, false))
        assertFalse(queue.offer(3, false))
        assertTrue(queue.isEmpty())
        assertFalse(queue.offer(4, false))
        assertTrue(queue.offer(5, true))
        assertTrue(queue.offer(6, true))
        assertEquals(6, queue.pollFirst())
        assertNull(queue.pollFirst())
    }

    @Test fun sessionResetRequiresAnIndependentFrame() {
        val queue = KeyframeQueue<Int>(1)
        assertTrue(queue.offer(1, true))
        queue.clear()
        assertFalse(queue.offer(2, false))
        assertTrue(queue.offer(3, true))
        assertEquals(3, queue.pollFirst())
    }
    @Test fun onlyActualIdrSlicesRestoreDependencies() {
        assertFalse(containsAnnexBIdr(byteArrayOf(0, 0, 1, 0x67, 1, 0, 0, 1, 0x68, 2)))
        assertFalse(containsAnnexBIdr(byteArrayOf(0, 0, 0, 1, 0x41, 5)))
        assertTrue(containsAnnexBIdr(byteArrayOf(0, 0, 1, 0x65, 7)))
        assertTrue(containsAnnexBIdr(byteArrayOf(0, 0, 0, 1, 0x65, 7)))
        for (size in 0..4) {
            assertFalse(containsAnnexBIdr(ByteArray(size)))
        }
    }
}
