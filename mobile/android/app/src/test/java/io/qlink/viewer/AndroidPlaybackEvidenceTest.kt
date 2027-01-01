package io.qlink.viewer

import org.junit.Assert.*
import org.junit.Test
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.launch
import kotlinx.coroutines.withTimeout

class AndroidPlaybackEvidenceTest {
    @Test fun noEvidenceAndWarmupAreNotZeroFps() {
        val w = TextureFrameWindow()
        assertNull(w.fps(5000))
        w.submit(10)
        w.latch(999, 100) // not our frame
        assertNull(w.fps(5000))
        w.latch(10, 100)
        assertNull(w.fps(1099))
        assertEquals(0f, w.fps(1100)!!, .001f)
    }

    @Test fun duplicateAcquisitionsCountOnceAndExpiredFramesDrop() {
        val w = TextureFrameWindow()
        for (i in 0..120) {
            val now = i * 10L
            w.submit(i.toLong())
            w.latch(i.toLong(), now)
            w.latch(i.toLong(), now)
        }
        assertEquals(100f, w.fps(1200)!!, .001f)
        assertEquals(1f, w.fps(2199)!!, .001f)
        assertEquals(0f, w.fps(2200)!!, .001f)
    }

    @Test fun staleSurfaceAndUnrenderedInputsNeverProduceFps() {
        val w = TextureFrameWindow()
        w.submit(400)
        w.reset()
        w.latch(400, 100)
        repeat(500) { w.submit(it.toLong() + 1000) }
        assertNull(w.fps(2000))
        w.latch(1000, 2300) // evicted
        assertNull(w.fps(4300))
    }

    @Test fun ptyTicketRejectsQueuedOpeningAndReadyAfterSwitch() {
        val g = PtyEventGate()
        val a = g.begin()
        val b = g.begin()
        assertFalse(g.accept("pty_opening", 99, a))
        assertFalse(g.accept("pty_ready", 99, a))
        assertFalse(g.accept("pty_output", 99, a))
        assertFalse(g.accept("pty_opening", 123, null))
        assertFalse(g.accept("pty_ready", 7, b))
        assertTrue(g.accept("pty_opening", 7, b))
        assertFalse(g.accept("pty_opening", 7, b))
        assertFalse(g.accept("pty_output", 7, a))
        assertFalse(g.accept("pty_ready", 6, b))
        assertTrue(g.accept("pty_ready", 7, b))
        assertTrue(g.accept("pty_output", 7, b))
    }

    @Test fun closedTerminalCannotBeRevivedByLateOpening() {
        val g = PtyEventGate()
        val a = g.begin()
        g.close()
        assertFalse(g.current(a))
        assertFalse(g.accept("pty_opening", 5, a))
        val b = g.begin()
        assertFalse(g.accept("pty_opening", 8, a))
        assertFalse(g.accept("pty_ready", 8, a))
        assertFalse(g.accept("pty_opening", 0, b))
        assertTrue(g.accept("pty_opening", 6, b))
    }
    @Test fun oldSurfaceCannotStealNewIdrOrOverwriteIt() {
        val b = EarlyIdrBuffer()
        b.begin(8)
        assertTrue(b.bufferIfSurfaceAbsent(8, 1, true, 90, byteArrayOf(8), 8))
        assertFalse(b.bufferIfSurfaceAbsent(7, 1, true, 45, byteArrayOf(7), 7))
        assertNull(b.consumeForSurface(7))
        assertEquals(8, b.consumeForSurface(8)?.data?.first()?.toInt())
        assertNull(b.consumeForSurface(8))
    }

    @Test fun lateReleaseCannotUndoANewerLease() = kotlinx.coroutines.runBlocking {
        val queue = OrderedControlLeases()
        val old = queue.nextIntent()
        val next = queue.nextIntent()
        val writes = mutableListOf<String>()
        queue.forTarget("pc", next) { writes.add("new acquire") }
        assertNull(queue.forTarget("pc", old) { writes.add("old release") })
        queue.forTarget("old-target", old) { writes.add("unrelated cleanup") }
        assertEquals(listOf("new acquire", "unrelated cleanup"), writes)
        assertTrue(queue.current(next))
        assertFalse(queue.current(old))
    }
    @Test fun attemptProgressNeverResetsAnEarlyKeyframe() {
        val g = MediaAttemptGate()
        repeat(30) { assertFalse(g.connecting()) }
        g.connected()
        assertTrue(g.connecting())
        repeat(30) { assertFalse(g.connecting()) }
        g.connected()
        assertTrue(g.terminal())
        assertFalse(g.terminal())
    }

    @Test fun telemetryCannotCrossRequestTransportAttemptOrClosedSession() {
        val f = SessionEventFence()
        assertTrue(f.accept(1, 1, 1, null, "connecting"))
        assertTrue(f.accept(1, 1, 1, "A", "connected"))
        assertFalse(f.accept(1, 1, 1, "X", null))
        assertTrue(f.accept(1, 1, 1, "A", "closed"))
        assertFalse(f.accept(1, 1, 1, "A", null))
        assertTrue(f.accept(1, 1, 2, "B", "connected"))
        assertFalse(f.accept(1, 1, 1, "A", null))
        assertFalse(f.accept(2, 1, 2, "B", null))
        assertTrue(f.accept(2, 2, 1, "C", "connected"))
    }
    @Test fun inFlightOldReleaseFinishesBeforeNewAcquisitionWithoutBlockingOtherDevices() = kotlinx.coroutines.runBlocking {
        withTimeout(3000) {
            val q = OrderedControlLeases()
            val old = q.nextIntent()
            val fresh = q.nextIntent()
            val gate = CompletableDeferred<Unit>()
            val writes = mutableListOf<String>()
            val release = launch(start = CoroutineStart.UNDISPATCHED) {
                q.forTarget("pc", old) { gate.await(); writes.add("released") }
            }
            val acquire = launch(start = CoroutineStart.UNDISPATCHED) {
                q.forTarget("pc", fresh) { writes.add("acquired") }
            }
            q.forTarget("phone", fresh) { writes.add("other") }
            assertEquals(listOf("other"), writes)
            gate.complete(Unit)
            release.join(); acquire.join()
            assertEquals(listOf("other", "released", "acquired"), writes)
        }
    }
    @Test fun surfaceReleaseHandoffCompletesOnceInEitherCallbackOrder() {
        val latch = RetirementLatch()
        var calls = 0
        latch.after { calls++ }
        assertEquals(0, calls)
        latch.finish()
        latch.finish()
        assertEquals(1, calls)
        latch.after { calls++ } // codec retired before Android delivered destruction
        assertEquals(2, calls)
    }
    @Test fun staleCloseCannotFenceNewTerminal() {
        val g = PtyEventGate()
        val a = g.begin()
        val b = g.begin()
        assertNull(g.retire(a))
        assertTrue(g.current(b))
        assertTrue(g.retire(b)!! > b)
        assertFalse(g.current(b))
        assertFalse(g.accept("pty_opening", 123, b))
    }

    @Test fun decodedDimensionsBelongOnlyToMatchedTextureInSameGeneration() {
        val f = TextureFrameWindow()
        val hd = 1920 to 1080
        val uh = 3840 to 2160
        f.submit(102L, hd)
        f.submit(103L, uh)
        f.latch(99L, 7)
        assertNull(f.latchedSize)
        f.latch(102L, 8)
        assertEquals(hd, f.latchedSize)
        f.reset()
        f.latch(103L, 12)
        assertNull(f.latchedSize)
    }

    @Test fun trueScaledPresentationRequiresBothEncoderAndLocalSize() {
        val q = 2560 to 1440
        val e = HostOutputEvidence(2560, 1440, "NVENC", false, 1920, 1080, 1920, 1080)
        for (tag in listOf("NVIDIA NIS+RCAS", "AMD FSR1 EASU+RCAS", "Intel XeSS-Spatial", "GPU Spatial SR")) {
            val hw = e.copy(encoder = "NVENC + " + tag)
            assertEquals("2k", hw.tier(q))
            assertNull(hw.tier(1920 to 1080))
            assertNull(hw.tier(null))
        }
        assertNull(e.copy(encoder = "requested SuperRes 2k, FSR maybe").tier(q))
        assertNull(e.tier(q))
        assertNull(e.copy(virtual = true, modeW = 3840, modeH = 2160).tier(q))
        assertEquals("2k", e.copy(virtual = true, modeW = 2560, modeH = 1440).tier(q))
    }

    @Test fun restoringNativeCannotUseUnknownOrAnotherDisplay() {
        val n = 1920 to 1080
        val e = HostOutputEvidence(1920, 1080, "NVENC", false, 1920, 1080, 1920, 1080)
        assertTrue(e.restored(n))
        assertFalse(e.restored(null))
        assertFalse(e.copy(virtual = null).restored(n))
        assertFalse(e.copy(virtual = true).restored(n))
        assertFalse(e.copy(nativeW = 0, nativeH = 0).restored(n))
        assertFalse(e.copy(encoder = "NVENC + GPU Spatial SR").restored(n))
        assertFalse(e.copy(modeW = 3840, modeH = 2160).restored(n))
        assertFalse(e.copy(w = 1280, h = 720).restored(1280 to 720))
    }

    @Test fun updateSuccessRequiresReturnedTargetVersionAndNewSession() {
        val old = SessionStamp(22L, 1L, "one")
        val new = SessionStamp(22L, 2L, "two")
        assertFalse(UpdateEvidence.verified(old, "2.3.2", HostVersionReceipt(old, "2.3.2")))
        assertFalse(UpdateEvidence.verified(old, "2.3.2", HostVersionReceipt(new, "2.3.1")))
        assertFalse(UpdateEvidence.verified(old, "2.3.2", null))
        assertFalse(UpdateEvidence.verified(old, "", HostVersionReceipt(new, "")))
        assertFalse(UpdateEvidence.verified(null, "2.3.2", HostVersionReceipt(new, "2.3.2")))
        assertFalse(UpdateEvidence.verified(old, "2.3.2", HostVersionReceipt(SessionStamp(21L, 9L, "older"), "2.3.2")))
        assertFalse(UpdateEvidence.verified(old, "2.3.2", HostVersionReceipt(SessionStamp(22L, 2L, "   "), "2.3.2")))
        assertFalse(UpdateEvidence.verified(old, "2.3.2", HostVersionReceipt(SessionStamp(0L, 2L, "two"), "2.3.2")))
        assertTrue(UpdateEvidence.verified(old, "v2.3.2", HostVersionReceipt(new, "2.3.2")))
        assertFalse(UpdateEvidence.verifiedAdvance(old, "2.3.0", "2.3.0", HostVersionReceipt(new, "2.3.0")))
        assertTrue(UpdateEvidence.verifiedAdvance(old, "2.3.0", "2.3.2", HostVersionReceipt(new, "2.3.2")))
    }

    @Test fun updateRetryNeverPreemptsLiveAttemptAndRejectsNonfiniteProgress() {
        assertFalse(UpdateEvidence.canRetry(false, false, 90_000L, 3_500L))
        assertFalse(UpdateEvidence.canRetry(true, true, 90_000L, 3_500L))
        assertFalse(UpdateEvidence.canRetry(false, true, 300L, 3_500L))
        assertFalse(UpdateEvidence.canRetry(false, true, 100L, 0L))
        assertFalse(UpdateEvidence.canRetry(false, true, -10L, 3_500L))
        assertTrue(UpdateEvidence.canRetry(false, true, 4_000L, 3_500L))
        for (s in listOf(null, "NaN", "Infinity", "-Infinity", "100.1", "-1")) assertNull(UpdateEvidence.progress(s))
        assertEquals(96f, UpdateEvidence.progress("96")!!, 0.01f)
    }
    @Test fun terminalActionRetainsTicketFromClickNotTicketFromDispatchTime() {
        val g = PtyEventGate()
        val queued = g.begin()
        assertFalse(g.canSend(queued, true))
        assertTrue(g.accept("pty_opening", 1, queued))
        assertFalse(g.canSend(queued, false))
        assertTrue(g.canSend(queued, true))
        val new = g.begin()
        assertTrue(g.accept("pty_opening", 8, new))
        assertFalse(g.canSend(queued, true))
        assertTrue(g.canSend(new, true))
        g.close()
        assertFalse(g.canSend(new, true))
    }
    @Test fun oldGenerationAndDequeuedWorkCannotAttachToNewDecoderAttempt() {
        val o = DecoderInputFence()
        assertNull(o.stamp(10))
        o.bind(10)
        val oldWork = o.stamp(10)!!
        o.bind(11)
        assertNull(o.stamp(10))
        assertFalse(o.valid(oldWork))
        val newWork = o.stamp(11)!!
        o.bind(11) // real transport retry reuses UI generation and TextureView
        assertFalse(o.valid(newWork))
        assertTrue(o.valid(o.stamp(11)!!))
    }
    @Test fun oldDecoderFeedbackCannotActOnReplacementTransportOrSurface() {
        val gate = DecoderCallbacks()
        val a = DecoderTransport(10, 1, 42)
        val b = DecoderTransport(10, 2, 42) // one native request retried internally
        gate.transport(a)
        val first = gate.attach(a)!!
        var count = 0
        gate.run(first) { count++ }
        val rotated = gate.attach(a)!!
        gate.detach(first) // late notification from retired texture
        gate.run(first) { count += 10 } // delayed render receipt/aspect/IDR
        gate.run(rotated) { count++ }
        gate.transport(b)
        assertNull(gate.attach(a))
        gate.run(rotated) { count += 100 }
        val current = gate.attach(b)!!
        gate.run(current) { count++ }
        gate.transport(null)
        gate.run(current) { count += 1000 }
        assertEquals(3, count)
    }
    @Test fun duplicateSubmissionBeforeOrAfterLatchCannotInflateDistinctPts() {
        val f = TextureFrameWindow()
        f.submit(42); f.submit(42); f.latch(42, 100); f.latch(42, 101)
        f.submit(42); f.latch(42, 600)
        f.submit(45); f.submit(44) // genuine decode reordering is still accepted
        f.latch(44, 800); f.latch(45, 801)
        assertEquals(2f, f.fps(1101)!!, .001f)
        repeat(260) { f.submit(300L + it) }
        f.submit(42); f.latch(42, 1200) // expired registration cannot resurrect
        assertEquals(2f, f.fps(1250)!!, .001f)
        f.reset()
        f.submit(42); f.latch(42, 1300)
        assertEquals(0f, f.fps(2300)!!, .001f)
    }
    @Test fun replacedOrClosedAssistPromptCannotSubmitToAnotherChallenge() {
        val f = AssistPromptFence()
        val old = AssistTicket(3, 1, 1); val next = AssistTicket(3, 1, 2)
        assertTrue(f.accept(old)); assertTrue(f.accept(next)); assertFalse(f.current(old))
        assertFalse(f.accept(old)); assertTrue(f.current(next))
        f.clear(); assertFalse(f.current(next)); assertFalse(f.accept(next))
        assertFalse(f.accept(AssistTicket(3, 1, 0)))
        assertTrue(f.accept(AssistTicket(4, 1, 1)))
        assertFalse(f.accept(AssistTicket(3, 99, 99)))
    }
}
