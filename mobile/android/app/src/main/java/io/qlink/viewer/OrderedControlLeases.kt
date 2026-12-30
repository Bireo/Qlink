package io.qlink.viewer

import java.util.concurrent.atomic.AtomicLong
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock

/** The Hub's control lease is keyed by device, not by JNI handle. Serialize operations
 * and reject an old delayed release when a newer lease for that target has already run. */
internal class OrderedControlLeases {
    private val intent = AtomicLong(0)
    private class Entry(val mutex: Mutex = Mutex(), var latest: Long = 0L)
    private val entries = mutableMapOf<String, Entry>()
    fun nextIntent(): Long = intent.incrementAndGet()
    fun current(stamp: Long): Boolean = intent.get() == stamp
    suspend fun <T> forTarget(target: String, stamp: Long, block: suspend () -> T): T? {
        val entry = synchronized(entries) { entries.getOrPut(target) { Entry() } }
        return entry.mutex.withLock {
            if (stamp < entry.latest) return@withLock null
            entry.latest = stamp
            block()
        }
    }
}
