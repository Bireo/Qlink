package io.qlink.viewer

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class DownloadProgressDisplayTest {
    private fun progress(received: Long, total: Long) =
        UpdateDownloadState.Downloading(received, total).progress

    @Test
    fun incompleteNeverShowsOneHundredPercent() {
        for (total in listOf(64L * 1024 * 1024, (1L shl 53) + 1, Long.MAX_VALUE)) {
            val almost = progress(total - 1, total)!!
            assertEquals(Math.nextDown(1f), almost, 0f)
            assertEquals(99, (almost * 100).toInt())
            assertEquals(1f, progress(total, total)!!, 0f)
        }
    }

    @Test
    fun unknownEmptyAndBoundedProgressKeepTheirSemantics() {
        assertNull(progress(12, 0))
        assertNull(progress(12, -1))
        assertEquals(0f, progress(0, 100)!!, 0f)
        assertEquals(0f, progress(-1, 100)!!, 0f)
        assertEquals(0.25f, progress(25, 100)!!, 0f)
        assertEquals(1f, progress(101, 100)!!, 0f)
    }
}
