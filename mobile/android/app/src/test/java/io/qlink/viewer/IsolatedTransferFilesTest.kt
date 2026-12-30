package io.qlink.viewer

import java.io.File
import java.io.InputStream
import java.io.IOException
import java.nio.file.Files
import org.junit.Assert.*
import org.junit.Test

class IsolatedTransferFilesTest {
    private fun sample(block: (File) -> Unit) {
        val root = Files.createTempDirectory("qlink-owned-transfer-test-").toFile().canonicalFile
        try { block(root) } finally {
            root.listFiles()?.forEach { item ->
                check(item.canonicalFile.parentFile == root && item.isFile)
                item.delete()
            }
            root.delete()
        }
    }
    @Test fun missingTruncatedAndFailingReadsNeverUploadPreviousSameName() = sample { dir ->
        val previous = File(dir, "same.mp4").apply { writeText("previous") }
        var sent = 0
        fun send(open: () -> InputStream?, size: Long?) = IsolatedTransferFiles.upload(dir, { true }, open, size) {
            sent++; Result.success(it.readText())
        }
        assertTrue(send({ null }, null).isFailure)
        val broken = object : InputStream() { override fun read(): Int = throw IOException("mock reader") }
        assertTrue(send({ broken }, null).isFailure)
        assertTrue(send({ "x".byteInputStream() }, 8L).isFailure)
        assertEquals(0, sent)
        assertEquals("new", send({ "new".byteInputStream() }, 3L).getOrThrow())
        assertEquals(1, sent)
        assertEquals(listOf(previous), dir.listFiles()!!.toList())
        assertEquals("previous", previous.readText())
    }
    @Test fun independentPausedStagingOnlyDeletesOwnedTemporaryFile() = sample { dir ->
        val original = File(dir, "chosen.txt").apply { writeText("untouched") }
        val a = IsolatedTransferFiles.stage(dir, { true }) { "first".byteInputStream() }.getOrThrow()
        val b = IsolatedTransferFiles.stage(dir, { true }) { "second".byteInputStream() }.getOrThrow()
        assertNotEquals(a, b)
        IsolatedTransferFiles.discardUpload(a); IsolatedTransferFiles.discardUpload(original)
        assertFalse(a.exists()); assertEquals("second", b.readText()); assertEquals("untouched", original.readText())
        IsolatedTransferFiles.discardUpload(b)
    }
    @Test fun changingAccountDuringStagingRejectsDataBeforeSend() = sample { dir ->
        val g = ToolAccountFence(); val ticket = g.capture()
        val result = IsolatedTransferFiles.upload(dir, { g.current(ticket) }, {
            g.pause(); g.resume(); "private".byteInputStream()
        }) { fail("must never send replaced account data"); Result.success(1) }
        assertTrue(result.isFailure); assertFalse(g.current(ticket)); assertTrue(dir.listFiles()!!.isEmpty())
    }
    @Test fun scopedPausePathsNeverCollideAcrossAccountTargetHubOrFullPath() = sample { dir ->
        fun partial(user: String="a", hub:String="https://one", host:String="one", path:String="/x/same.mp4") =
            IsolatedTransferFiles.partial(dir,user,hub,host,path)
        val own = partial(); val legacy = File(dir,"same.mp4.qlinkpart").apply { writeText("legacy") }
        assertEquals(5, setOf(own,partial(user="b"),partial(hub="https://two"),partial(host="two"),partial(path="/y/same.mp4")).size)
        assertNotEquals(own, legacy); assertEquals("legacy", legacy.readText())
        assertEquals(own, partial()); assertTrue(own.name.matches(Regex("v2-[a-f0-9]{64}\\.qlinkpart")))
        val first = IsolatedTransferFiles.acquire(own)!!; assertNull(IsolatedTransferFiles.acquire(own))
        first.close(); val next = IsolatedTransferFiles.acquire(own)!!; first.close()
        assertNull(IsolatedTransferFiles.acquire(own)); next.close()
    }
    @Test fun retiringHandleDrainsInflightCallOffCallerAndDestroysOnlyOriginalOnce() {
        val old = NativeHandleLifetime(); val fresh = NativeHandleLifetime()
        val entered = java.util.concurrent.CountDownLatch(1)
        val resume = java.util.concurrent.CountDownLatch(1)
        val destroyed = java.util.concurrent.CountDownLatch(1)
        val cancelled = java.util.concurrent.CountDownLatch(1)
        val events = java.util.concurrent.CopyOnWriteArrayList<String>()
        val reader = Thread {
            old.use({ 41L }) { pin ->
                events.add("enter:$pin"); entered.countDown()
                check(resume.await(5, java.util.concurrent.TimeUnit.SECONDS))
                events.add("exit:$pin")
            }
        }
        reader.start()
        try {
            assertTrue(entered.await(5, java.util.concurrent.TimeUnit.SECONDS))
            old.close(41L, { events.add("cancel"); cancelled.countDown() }, { job -> Thread(job).start() }, { ptr -> events.add("free:$ptr"); destroyed.countDown() })
            assertTrue(old.isClosing); assertNull(old.use({ 42L }) { fail("retired") })
            old.close(42L, { fail("duplicate cancel") }, { fail("duplicate reaper") }, { fail("wrong handle") })
            assertEquals(42L, fresh.use({ 42L }) { it }); assertEquals(1L, destroyed.count)
            assertTrue(cancelled.await(5, java.util.concurrent.TimeUnit.SECONDS))
            resume.countDown(); assertTrue(destroyed.await(5, java.util.concurrent.TimeUnit.SECONDS))
            assertEquals(listOf("enter:41","cancel","exit:41","free:41"),events.toList())
        } finally { resume.countDown(); reader.join(5000) }
    }
    @Test fun callbackDuringDisconnectAndQueuedOldOperationCannotEnterRetiredHandle() {
        val owner = NativeHandleLifetime()
        var reaper: (() -> Unit)? = null; var freed = 0L
        val delayed = { owner.use({ fail("must not read replacement pointer"); 99L }) { it } }
        owner.close(17L, {
            assertNull(delayed()) // potential JNI -> Java callback while disconnect is draining
        }, { reaper = it }, { freed = it })
        assertEquals(0L,freed); assertNull(delayed())
        reaper!!(); assertEquals(17L,freed)
    }
    @Test fun toolsGenerationIsCapturedBeforeDispatchIncludingValidZero() {
        val gate = ToolAccountFence(); val account = gate.capture()
        var currentNative = 0L
        val captured = gate.bindNative(account) { currentNative }
        val lateWorker = { captured == currentNative }
        assertEquals(0L, captured); assertTrue(lateWorker())
        gate.pause(); currentNative++; gate.resume()
        assertFalse(lateWorker()); assertFalse(gate.current(account))
        assertEquals(-1L, gate.bindNative(account) { fail("must never borrow next account"); currentNative })
        assertEquals(1L, gate.bindNative(gate.capture()) { currentNative })
    }
    @Test fun logoutDuringNativeGenerationLookupRejectsBothOldAndReplacementTickets() {
        val gate = ToolAccountFence(); val account = gate.capture()
        assertEquals(-1L, gate.bindNative(account) { gate.pause(); gate.resume(); 9L })
        assertEquals(-1L, gate.bindNative(gate.capture()) { -1L })
        assertEquals(9L, gate.bindNative(gate.capture()) { 9L })
    }
    @Test fun staleFilePickerResultCannotSendToAChangedDestinationOrAccount() {
        val gate = UploadPickerFence()
        val a = UploadSelection(1, "hub", "old", "/dir", false)
        for (b in listOf(a.copy(accountTicket = 2), a.copy(service="other"), a.copy(target="new"), a.copy(directory="/other"), a.copy(mobile=true))) {
            assertTrue(gate.begin(a)); assertFalse(gate.begin(b)); assertNull(gate.take(b)); assertNull(gate.take(a))
        }
        assertTrue(gate.begin(a)); gate.cancel(); assertNull(gate.take(a))
        assertTrue(gate.begin(a)); assertEquals(a,gate.take(a)); assertNull(gate.take(a))
    }
    @Test fun completedSaveKeepsExistingSameNameAndCreatesSeparateFile() = sample { dir ->
        val kept = File(dir,"movie.mp4").apply { writeText("old") }
        val incoming = File(dir,"v2-incoming.qlinkpart").apply { writeText("new") }
        val saved = IsolatedTransferFiles.publishLegacy(incoming, dir, "movie.mp4")
        assertEquals("old", kept.readText()); assertEquals("movie (1).mp4",saved.name); assertEquals("new", saved.readText())
        assertFalse(incoming.exists())
        assertTrue(runCatching { IsolatedTransferFiles.publishLegacy(incoming,dir,"movie.mp4") }.isFailure)
        assertEquals("old", kept.readText()); assertEquals("new", saved.readText())
    }
}
