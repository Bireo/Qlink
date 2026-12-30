package io.qlink.viewer

import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import kotlinx.coroutines.runBlocking
import org.junit.Assert.*
import org.junit.Test

class ScopedMicLifecycleTest {
    private val a = DecoderTransport(1, 1, 1)
    private val b = DecoderTransport(2, 1, 2)
    private val retry = DecoderTransport(1, 2, 1)

    @Test fun originalMicLeaseIsRevokedBeforeRearmAndOldStopCannotAffectNew() {
        val events = mutableListOf<Triple<DecoderTransport,Long,Boolean>>()
        val gate = MicCaptureGate { stamp, token, enabled -> events.add(Triple(stamp,token,enabled)); 0 }
        gate.bind(a); val old = gate.begin(a)!!
        gate.revoke()
        val next = gate.begin(a)!!
        assertTrue(next.token > old.token)
        gate.end(old)
        assertEquals(3, events.size)
        assertTrue(gate.current(next))
        assertEquals(1, gate.send(old,{true},shortArrayOf(1)) { _,_,_ -> fail("old PCM"); 0 })
        assertEquals(0, gate.send(next,{true},shortArrayOf(2)) { stamp,ticket,pcm ->
            assertEquals(a,stamp);assertEquals(next.token,ticket);assertEquals(2,pcm[0].toInt());0
        })
        gate.end(next); assertFalse(gate.current(next))
        assertEquals(listOf(true,false,true,false),events.map{it.third})
    }

    @Test fun nativeFailureCannotOpenMicAndPermissionDenialCannotSend() {
        var result = 1
        var nativeCalls = 0
        val gate = MicCaptureGate { _,_,_ -> nativeCalls++; result }
        gate.bind(a)
        assertNull(gate.begin(a))
        result = 0
        val valid = gate.begin(a)!!
        assertEquals(1, gate.send(valid,{false},shortArrayOf(1)) { _,_,_ -> fail("denied"); 0 })
        gate.bind(retry)
        assertNull(gate.begin(a))
        assertFalse(gate.current(valid))
        assertTrue(nativeCalls >= 3)
    }

    @Test fun blockedOldReadCannotInjectIntoReplacementTransport() {
        val gate = MicCaptureGate { _,_,_ -> 0 }
        gate.bind(a); val old = gate.begin(a)!!
        val entered = CountDownLatch(1); val resume = CountDownLatch(1)
        val submitted = mutableListOf<Short>()
        val outcome = java.util.concurrent.atomic.AtomicReference<MicPumpExit>()
        val t = Thread {
            outcome.set(runBlocking {
                pumpMicPcm(1,{gate.current(old)},
                    { dst, offset, len ->
                        entered.countDown(); check(resume.await(5,TimeUnit.SECONDS))
                        java.util.Arrays.fill(dst,offset,offset+len,77.toShort()); len
                    }, { fail("no delay needed") },
                    { pcm -> gate.send(old,{true},pcm) { _,_,data -> submitted.add(data[0]);0 } })
            })
        }
        t.start()
        try {
            assertTrue(entered.await(5,TimeUnit.SECONDS))
            gate.bind(b); val next = gate.begin(b)!!
            resume.countDown(); t.join(5000)
            assertFalse(t.isAlive); assertEquals(MicPumpExit.REVOKED,outcome.get())
            assertTrue(submitted.isEmpty()); assertTrue(gate.current(next))
        } finally { resume.countDown();t.join(5000) }
    }

    @Test fun stereoShortReadsWaitAndAccumulateExactlyOneFull20MsBlock() = runBlocking {
        val values = ShortArray(1920){ it.toShort() }; var offset = 0; var waits = 0
        val chunks = java.util.ArrayDeque(listOf(17,0,511,1392))
        var active = true; val packets = mutableListOf<ShortArray>()
        val result = pumpMicPcm(2,{active},
            { dst,pos,remaining ->
                val n=chunks.removeFirst().coerceAtMost(remaining)
                values.copyInto(dst,pos,offset,offset+n); offset += n; n
            }, { waits++ },
            { data -> packets.add(data.copyOf());active=false;0 })
        assertEquals(MicPumpExit.REVOKED,result); assertEquals(1,waits); assertEquals(1920,offset)
        assertEquals(1,packets.size);assertArrayEquals(values,packets.single())
    }

    @Test fun monoReadsAreDuplicatedWithoutSamplesFromRetiredPartials() = runBlocking {
        var active = true; var call = 0
        val packets = mutableListOf<ShortArray>()
        val oldResult = pumpMicPcm(1,{active},
            { dst,pos,_ ->
                if (++call == 1) { dst[pos]=99;1 } else { active=false;0 }
            }, {}, { data -> packets.add(data.copyOf());0 })
        assertEquals(MicPumpExit.REVOKED,oldResult);assertTrue(packets.isEmpty())
        active=true; val values = ShortArray(960){ it.toShort() }
        pumpMicPcm(1,{active},
            { dst,pos,len -> values.copyInto(dst,pos,pos,pos+len);len }, {},
            { data -> packets.add(data.copyOf());active=false;0 })
        assertEquals(1,packets.size)
        assertArrayEquals(ShortArray(1920){ values[it/2] },packets.single())
    }

    @Test fun zeroReadWaitIsCancellableAndOldRecordingEndsWithoutSend() = runBlocking {
        var active = true;var reads = 0;var waits = 0
        val stop = pumpMicPcm(1,{active},{_,_,_->reads++;0},{waits++;active=false},
            {fail("zero bytes must not send");0})
        assertEquals(MicPumpExit.REVOKED,stop);assertEquals(1,reads);assertEquals(1,waits)
    }

    @Test fun staleNativeReceiptAndQueueFailureAreNotTreatedAsSuccessfulCapture() = runBlocking {
        var sent = 0
        val stale = pumpMicPcm(2,{true},{_,_,n->n},{},{sent++;1})
        assertEquals(MicPumpExit.TRANSPORT_CHANGED,stale);assertEquals(1,sent)
        val full = pumpMicPcm(2,{true},{_,_,n->n},{},{sent++;-2})
        assertEquals(MicPumpExit.SEND_FAILED,full);assertEquals(51,sent)
    }

    @Test fun destroySealsWithoutAwaitingLongNativeCancellation() {
        val holder = NativeHandleLifetime()
        val cancellation = CountDownLatch(1); val allowCancel = CountDownLatch(1)
        val freed = CountDownLatch(1)
        holder.close(17L, { cancellation.countDown();check(allowCancel.await(5,TimeUnit.SECONDS)) },
            { job -> Thread(job).start() }, { ptr -> assertEquals(17L,ptr);freed.countDown() })
        try {
            assertTrue(cancellation.await(5,TimeUnit.SECONDS))
            assertTrue(holder.isClosing);assertNull(holder.use({fail("retired");17L}){it})
            assertEquals(1L,freed.count)
        } finally { allowCancel.countDown() }
        assertTrue(freed.await(5,TimeUnit.SECONDS))
    }

    @Test fun permissionPollingReducesPartialReadsButNeverCachesAnActualSubmit() {
        var clock = 0L;var granted = true;var checks = 0
        val p = MicPermissionPolling({ clock },{ checks++; granted })
        repeat(20) { clock+=4; assertTrue(p.beforeRead()) }
        assertEquals(1,checks)
        clock += 1; assertTrue(p.beforeSubmit()); assertEquals(2,checks)
        granted=false; clock+=1
        assertTrue(p.beforeRead()) // Only allowed to read; no consent receipt to send.
        assertFalse(p.beforeSubmit());assertEquals(3,checks)
        assertFalse(p.beforeRead())
        granted=true;clock+=100
        assertTrue(p.beforeRead());assertEquals(4,checks)
        granted=false;clock+=100
        assertFalse(p.beforeRead());assertEquals(5,checks)
    }

    @Test fun revokedActualPermissionDropsCompletedPcmEvenWhenPartialReadCacheWasValid() = runBlocking {
        var granted = true; var clock=0L; var submitted=0
        val p = MicPermissionPolling({clock},{granted})
        val gate = MicCaptureGate { _,_,_ -> 0 };gate.bind(a);val lease=gate.begin(a)!!
        fun local() = gate.current(lease)
        val result=pumpMicPcm(2,{local() && p.beforeRead()},
            { dst,pos,len -> dst[pos]=1;clock+=10;granted=false;len }, {},
            { pcm ->
                if (!local() || !p.beforeSubmit()) 1
                else gate.send(lease,::local,pcm){_,_,_->submitted++;0}
            })
        assertEquals(MicPumpExit.TRANSPORT_CHANGED,result);assertEquals(0,submitted)
        gate.end(lease)
    }

    @Test fun thermalStatusMappingPreservesExistingPolicySeverityAndRecovery() {
        assertEquals(listOf(0,0,1,2,3,3,3),(0..6).map(CodecCapabilityProbe::thermalLevel))
        assertEquals(0,CodecCapabilityProbe.thermalLevel(-1))
        assertEquals(3,CodecCapabilityProbe.thermalLevel(99))
    }

    @Test fun retiredObserverCannotDeliverQueuedHeatOrNetworkStateToReplacement() {
        val old = LifecycleCallbackFence(); val fresh = LifecycleCallbackFence()
        val trace = mutableListOf<Int>()
        assertTrue(old.emit{trace.add(1)})
        val queued = { old.emit {trace.add(3)} }
        old.retire()
        assertFalse(queued())
        assertTrue(fresh.emit{trace.add(0)})
        assertEquals(listOf(1,0),trace)
    }

    private fun device(os:String,online:Boolean=true,host:Boolean=true,allowed:Boolean=true) =
        AccountDevice("target","123456789","host",os,"",allowed,false,online,host)

    @Test fun mobileFilesPresenceNeverMeansDesktopCapability() {
        for (os in listOf("android","iOS","iPadOS","iPhone","iPad")) {
            assertEquals(DesktopEntryBlock.FILE_ONLY,desktopEntryBlock(device(os),"target","self"))
            assertEquals(DesktopEntryBlock.FILE_ONLY,desktopEntryBlock(device(os),"target","self",recovery=true,unknownAssist=true))
        }
        assertEquals(DesktopEntryBlock.DISABLED,desktopEntryBlock(device("Windows",allowed=false),"target","self"))
        assertEquals(DesktopEntryBlock.UNKNOWN,desktopEntryBlock(device("unknown"),"target","self"))
        assertEquals(DesktopEntryBlock.SELF,desktopEntryBlock(device("Windows"),"self","self"))
    }

    @Test fun desktopHostAndExplicitRecoveryOrAssistMaintainOriginalEntryRoutes() {
        for (os in listOf("Windows","macOS","Linux","Darwin")) {
            assertNull(desktopEntryBlock(device(os),"target","self"))
            assertEquals(DesktopEntryBlock.NOT_LIVE,desktopEntryBlock(device(os,host=false),"target","self"))
            assertNull(desktopEntryBlock(device(os,online=false,host=false),"target","self",recovery=true))
        }
        assertNull(desktopEntryBlock(null,"external","self",unknownAssist=true))
        assertEquals(DesktopEntryBlock.UNKNOWN,desktopEntryBlock(null,"external","self"))
    }
}
