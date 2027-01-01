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

    @Test fun keepPendingIdrPreservesHeadIdrOnOverflowUntilConsumed() {
        val queue = KeyframeQueue<Int>(3, keepPendingIdr = true)
        assertTrue(queue.offer(10, true))
        assertTrue(queue.offer(11, false))
        assertTrue(queue.offer(12, false))
        // Overflow trims dependent P-frames back to the pending IDR without dropping it.
        assertFalse(queue.offer(13, false))
        assertEquals(1, queue.size())
        // Further dependent frames remain blocked until another IDR or dequeue resets chain.
        assertFalse(queue.offer(14, false))
        assertEquals(10, queue.pollFirst())
        assertTrue(queue.isEmpty())

        // Once the IDR was already consumed (idrAtHead == false), overflow clears remaining P-frames.
        assertTrue(queue.offer(20, true))
        assertEquals(20, queue.pollFirst())
        assertTrue(queue.offer(21, false))
        assertTrue(queue.offer(22, false))
        assertTrue(queue.offer(23, false))
        assertFalse(queue.offer(24, false))
        assertTrue(queue.isEmpty())
    }
}
