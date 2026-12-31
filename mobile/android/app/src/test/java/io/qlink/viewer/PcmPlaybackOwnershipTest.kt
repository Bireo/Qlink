package io.qlink.viewer

import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger
import org.junit.Assert.*
import org.junit.Test

class PcmPlaybackOwnershipTest {
    private val timeout = 5L
    private fun await(latch: CountDownLatch) = assertTrue(latch.await(timeout, TimeUnit.SECONDS))

    private class Sink(val action: (ShortArray, Int, Int) -> Int) : PcmPlaybackSink {
        val owners = CopyOnWriteArrayList<Thread>()
        val starts = AtomicInteger()
        val closes = AtomicInteger()
        val closed = CountDownLatch(1)
        override val underrunCount: Int get() { owners.add(Thread.currentThread()); return 0 }
        override fun write(pcm: ShortArray, offset: Int, count: Int): Int {
            owners.add(Thread.currentThread())
            return action(pcm, offset, count)
        }
        override fun startIfNeeded() {
            owners.add(Thread.currentThread())
            starts.incrementAndGet()
        }
        override fun dispose() {
            owners.add(Thread.currentThread())
            closes.incrementAndGet()
            closed.countDown()
        }
    }

    @Test fun shortWritesAdvanceByAcceptedShortsAndZeroPreservesOffset() {
        val first = ShortArray(8)
        val second = ShortArray(8)
        val seen = CopyOnWriteArrayList<Pair<Int, Int>>()
        val done = CountDownLatch(1)
        val sink = Sink { pcm, offset, count ->
            if (pcm === first) {
                seen.add(offset to count)
                when (seen.size) { 1 -> 2; 2 -> 0; 3 -> 4; else -> count }
            } else {
                done.countDown()
                count
            }
        }
        val p = LowLatencyAudioPlayer { _, _ -> sink }
        try {
            p.writePcm(48000, 2, first)
            p.writePcm(48000, 2, second)
            await(done)
            assertEquals(listOf(0 to 8, 2 to 6, 2 to 6, 6 to 2), seen.toList())
        } finally { p.release() }
        await(sink.closed)
        assertEquals(1, sink.closes.get())
        assertEquals(1, sink.owners.distinct().size)
        assertNotSame(Thread.currentThread(), sink.owners.first())
    }

    @Test fun retireDuringWriteDoesNotWaitForOrDisposeFromCaller() {
        val entered = CountDownLatch(1)
        val allow = CountDownLatch(1)
        val called = AtomicInteger()
        val sink = Sink { _, _, _ ->
            called.incrementAndGet()
            entered.countDown()
            allow.await(10, TimeUnit.SECONDS)
            2
        }
        val p = LowLatencyAudioPlayer { _, _ -> sink }
        try {
            repeat(2) { p.writePcm(48000, 2, ShortArray(8)) }
            await(entered)
            // The owner is still inside fake device I/O. Release must not touch its sink.
            p.release()
            p.release()
            p.writePcm(48000, 2, ShortArray(8))
            assertEquals(0, sink.closes.get())
        } finally { allow.countDown(); p.release() }
        await(sink.closed)
        assertEquals(1, called.get())
        assertEquals(0, sink.starts.get())
        assertEquals(1, sink.closes.get())
        assertEquals(1, sink.owners.distinct().size)
    }

    @Test fun resetCancelsOldTailAndDisposesBeforeNewSink() {
        val entered = CountDownLatch(1)
        val allow = CountDownLatch(1)
        val gotNew = CountDownLatch(2)
        val opens = AtomicInteger()
        val old = Sink { _, _, _ ->
            entered.countDown()
            allow.await(10, TimeUnit.SECONDS)
            2
        }
        val one = ShortArray(8)
        val two = ShortArray(8)
        val seen = CopyOnWriteArrayList<ShortArray>()
        val next = Sink { pcm, _, n -> seen.add(pcm); gotNew.countDown(); n }
        val priorDisposal = AtomicInteger()
        val p = LowLatencyAudioPlayer { _, _ ->
            if (opens.getAndIncrement() == 0) old else {
                priorDisposal.set(old.closes.get()); next
            }
        }
        try {
            repeat(2) { p.writePcm(48000, 2, ShortArray(8)) }
            await(entered)
            p.resetForNewSession()
            p.writePcm(48000, 2, one)
            p.writePcm(48000, 2, two)
            allow.countDown()
            await(gotNew)
            assertEquals(1, priorDisposal.get())
            assertEquals(0, old.starts.get())
            assertEquals(listOf(one, two), seen.toList())
        } finally { allow.countDown(); p.release() }
        await(next.closed)
    }

    @Test fun deadSinkAfterPartialTransferNeverReplaysAcceptedAudio() {
        val arrived = CountDownLatch(1)
        val proceed = CountDownLatch(1)
        val done = CountDownLatch(2)
        val first = ShortArray(8)
        val a = ShortArray(8)
        val b = ShortArray(8)
        val calls = CopyOnWriteArrayList<Int>()
        val old = Sink { _, offset, _ ->
            calls.add(offset)
            if (offset == 0) { arrived.countDown(); proceed.await(10, TimeUnit.SECONDS); 2 } else -6
        }
        val seen = CopyOnWriteArrayList<ShortArray>()
        val next = Sink { pcm, _, count -> seen.add(pcm); done.countDown(); count }
        val opened = AtomicInteger()
        val p = LowLatencyAudioPlayer { _, _ -> if (opened.getAndIncrement() == 0) old else next }
        try {
            p.writePcm(48000, 2, first)
            p.writePcm(48000, 2, a)
            await(arrived)
            p.writePcm(48000, 2, b)
            proceed.countDown()
            await(done)
            assertEquals(listOf(0, 2), calls.toList())
            assertEquals(listOf(a, b), seen.toList())
            assertEquals(1, old.closes.get())
        } finally { proceed.countDown(); p.release() }
        await(next.closed)
    }

    @Test fun zeroProgressNeitherStartsPlaybackNorHoldsFailedTrackForever() {
        val writes = AtomicInteger()
        val sink = Sink { _, _, _ -> writes.incrementAndGet(); 0 }
        val p = LowLatencyAudioPlayer { _, _ -> sink }
        try {
            repeat(2) { p.writePcm(48000, 2, ShortArray(8)) }
            await(sink.closed)
            assertTrue(writes.get() >= 2)
            assertEquals(0, sink.starts.get())
            assertEquals(1, sink.closes.get())
        } finally { p.release() }
    }

    @Test fun malformedFramesCannotPrimeOrReachHardware() {
        val seen = CopyOnWriteArrayList<ShortArray>()
        val done = CountDownLatch(2)
        val sink = Sink { pcm, _, n -> seen.add(pcm); done.countDown(); n }
        val p = LowLatencyAudioPlayer { _, _ -> sink }
        val a = ShortArray(8)
        val b = ShortArray(8)
        try {
            p.writePcm(0, 2, ShortArray(8))
            p.writePcm(48000, 3, ShortArray(12))
            p.writePcm(48000, 2, ShortArray(3))
            p.writePcm(48000, 2, a)
            p.writePcm(48000, 2, b)
            await(done)
            assertEquals(listOf(a, b), seen.toList())
        } finally { p.release() }
        await(sink.closed)
    }
}
