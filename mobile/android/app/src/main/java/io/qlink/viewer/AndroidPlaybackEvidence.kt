package io.qlink.viewer

/** Called under the decoder queue lock. Only a TextureView acquisition matching a
 * submitted PTS in this generation counts. This measures texture latching, not photons. */
internal class TextureFrameWindow {
    private val submitted = LongArray(256) { Long.MIN_VALUE }
    private val consumed = BooleanArray(256)
    private var highestPts = Long.MIN_VALUE
    private var expiredThrough = Long.MIN_VALUE
    private val sizes = arrayOfNulls<Pair<Int, Int>>(256)
    var latchedSize: Pair<Int, Int>? = null
        private set
    private val latchedAt = LongArray(256) { Long.MIN_VALUE }
    private var writePts = 0
    private var writeTime = 0
    private var firstLatch = -1L

    fun reset() {
        submitted.fill(Long.MIN_VALUE)
        consumed.fill(false)
        highestPts = Long.MIN_VALUE
        expiredThrough = Long.MIN_VALUE
        sizes.fill(null)
        latchedSize = null
        latchedAt.fill(Long.MIN_VALUE)
        writePts = 0
        writeTime = 0
        firstLatch = -1L
    }

    fun submit(ptsUs: Long, size: Pair<Int, Int>? = null) {
        if (ptsUs < 0L || ptsUs <= expiredThrough) return
        // Monotonic presentation is O(1). Search only a repeat or a reordering.
        if (ptsUs <= highestPts && submitted.any { it == ptsUs }) return
        highestPts = maxOf(highestPts, ptsUs)
        expiredThrough = maxOf(expiredThrough, submitted[writePts])
        consumed[writePts] = false
        sizes[writePts] = size
        submitted[writePts] = ptsUs
        writePts = (writePts + 1) % submitted.size
    }

    fun latch(ptsUs: Long, nowMs: Long) {
        if (ptsUs < 0 || nowMs < 0) return
        // Search newest first: on an active stream this normally costs one comparison.
        var idx = (writePts + submitted.size - 1) % submitted.size
        repeat(submitted.size) {
            if (submitted[idx] == ptsUs) {
                if (consumed[idx]) return
                consumed[idx] = true
                latchedSize = sizes[idx]
                if (firstLatch < 0L) firstLatch = nowMs
                latchedAt[writeTime] = nowMs
                writeTime = (writeTime + 1) % latchedAt.size
                return
            }
            idx = (idx + submitted.size - 1) % submitted.size
        }
    }

    fun fps(nowMs: Long): Float? {
        if (firstLatch < 0L || nowMs - firstLatch < 1000L) return null
        return latchedAt.count { it > nowMs - 1000L && it <= nowMs }.toFloat()
    }
}

/** Per-dialog subscription filter. Delayed output from a closed epoch cannot revive it. */
internal class PtyEventGate {
    companion object {
        private val tickets = java.util.concurrent.atomic.AtomicLong(0L)
        fun nextBarrier(): Long = tickets.incrementAndGet()
    }
    @Volatile private var expectedTicket = 0L
    private var activeEpoch = 0L

    fun begin(): Long {
        activeEpoch = 0L
        return tickets.incrementAndGet().also { expectedTicket = it }
    }
    fun close() { expectedTicket = 0L; activeEpoch = 0L }
    fun retire(ticket: Long): Long? {
        if (!current(ticket)) return null
        close()
        return tickets.incrementAndGet()
    }
    fun current(ticket: Long): Boolean = ticket > 0L && ticket == expectedTicket

    fun canSend(ticket: Long, connected: Boolean) = connected && activeEpoch > 0 && current(ticket)

    fun accept(type: String, epoch: Long?, ticket: Long?): Boolean {
        if (ticket == null || !current(ticket) || epoch == null || epoch <= 0L) return false
        if (type == "pty_opening") {
            if (activeEpoch != 0L) return false
            activeEpoch = epoch
            return true
        }
        return activeEpoch == epoch
    }
}

/** UI-thread only. Native epoch alone cannot distinguish transport retries inside one
 * connect request. A late event from a retired attempt must not overwrite the new HUD. */
internal class SessionEventFence {
    private var seenEpoch = 0L
    private var seenAttempt = -1L
    private var sessionId: String? = null
    private var closed = false

    fun accept(currentEpoch: Long, eventEpoch: Long, attempt: Long, sid: String?, phase: String?): Boolean {
        if (eventEpoch <= 0 || eventEpoch != currentEpoch || attempt < 0) return false
        if (seenEpoch != eventEpoch || attempt > seenAttempt) {
            seenEpoch = eventEpoch
            seenAttempt = attempt
            sessionId = null
            closed = false
        }
        if (attempt != seenAttempt || closed) return false
        if (sid != null && sessionId != null && sid != sessionId) return false
        if (sid != null) sessionId = sid
        if (phase == "closed") closed = true
        return true
    }
}

/** Per UI connection request. A stage string is not a new media lifetime. */
internal class MediaAttemptGate {
    private enum class Phase { CONNECTING, CONNECTED, TERMINAL }
    private var phase = Phase.CONNECTING
    fun connected() { phase = Phase.CONNECTED }
    fun connecting(): Boolean {
        val reset = phase == Phase.CONNECTED
        phase = Phase.CONNECTING
        return reset
    }
    fun terminal(): Boolean {
        if (phase == Phase.TERMINAL) return false
        phase = Phase.TERMINAL
        return true
    }
}

/** TextureView transfers a destroyed texture to the app by returning false. Drain its
 * release callback once, outside the lock, after the decoder drops its Surface. */
internal class RetirementLatch {
    private var finished = false
    private var handlers = mutableListOf<() -> Unit>()
    fun after(handler: () -> Unit) {
        val runNow = synchronized(this) {
            if (finished) true else { handlers.add(handler); false }
        }
        if (runNow) handler()
    }
    fun finish() {
        val pending = synchronized(this) {
            if (finished) return
            finished = true
            handlers.also { handlers = mutableListOf() }
        }
        pending.forEach { it() }
    }
}

/** The host encoding receipt and this decoder's actually latched output must agree.
 * A display description, selected resolution or control ACK alone is not evidence. */
internal data class HostOutputEvidence(
    val w: Int, val h: Int, val encoder: String, val virtual: Boolean?,
    val modeW: Int, val modeH: Int, val nativeW: Int, val nativeH: Int,
) {
    private fun near(a: Int, b: Int) = a >= 160 && b >= 160 && kotlin.math.abs(a - b) <= 16
    private fun latched(size: Pair<Int, Int>?) =
        size != null && near(w, size.first) && near(h, size.second)
    private fun activeGpuScaler(): Boolean =
        listOf("NVIDIA NIS+RCAS", "AMD FSR1 EASU+RCAS", "Intel XeSS-Spatial", "GPU Spatial SR")
            .any { encoder.endsWith(" + $it") }
    fun tier(size: Pair<Int, Int>?): String? {
        if (!latched(size) || encoder.isBlank()) return null
        if (!activeGpuScaler() && !(virtual == true && near(modeW, w) && near(modeH, h))) return null
        return when {
            near(w, 3840) && near(h, 2160) -> "4k"
            near(w, 2560) && near(h, 1440) -> "2k"
            else -> null
        }
    }
    fun restored(size: Pair<Int, Int>?) =
        latched(size) && encoder.isNotBlank() && !activeGpuScaler() && virtual == false &&
        near(w, nativeW) && near(h, nativeH) && near(w, modeW) && near(h, modeH)
}

/** Update success needs a different transport/session and the newly running binary's
 * exact advertised version. A first frame or a result file from an earlier upgrade is not proof. */
internal data class SessionStamp(val epoch: Long, val attempt: Long, val sid: String)
internal data class HostVersionReceipt(val session: SessionStamp, val version: String)
internal object UpdateEvidence {
    private val versionPattern = Regex("[0-9]+(?:[.][0-9]+){1,3}(?:[-+][A-Za-z0-9.-]+)?")
    fun version(raw: String?) = raw?.trim()?.removePrefix("v")?.removePrefix("V")
        ?.takeIf { versionPattern.matches(it) }
    fun verified(from: SessionStamp?, target: String?, returned: HostVersionReceipt?): Boolean {
        if (from == null || returned == null || returned.session == from) return false
        if (returned.session.epoch <= 0L || returned.session.attempt <= 0L || returned.session.sid.isBlank()) return false
        if (returned.session.epoch < from.epoch) return false
        val wanted = version(target) ?: return false
        return version(returned.version) == wanted
    }
    fun verifiedAdvance(
        from: SessionStamp?,
        fromVersion: String?,
        target: String?,
        returned: HostVersionReceipt?,
    ): Boolean {
        val wanted = version(target) ?: return false
        if (version(fromVersion) == wanted) return false
        return verified(from, target, returned)
    }
    fun progress(raw: String?): Float? = raw?.toFloatOrNull()?.takeIf { it.isFinite() && it in 0f..100f }
    fun canRetry(connected: Boolean, terminal: Boolean, elapsed: Long, threshold: Long): Boolean =
        !connected && terminal && elapsed >= 0L && threshold > 0L && elapsed >= threshold
}

/** Access under the decoder queue lock. A popped frame also retains its attempt stamp:
 * same-surface reconnects may reuse the Java decoder object but not in-flight work. */
internal class DecoderInputFence {
    private var owner: Long? = null
    private var attempt = 0L
    fun bind(generation: Long) { owner = generation; attempt++ }
    fun stamp(generation: Long): Long? = if (owner == generation) attempt else null
    fun valid(stamp: Long) = owner != null && attempt == stamp
}

internal data class DecoderTransport(val epoch: Long, val attempt: Long, val generation: Long)
internal class DecoderCallbacks {
    class Lease(val transport: DecoderTransport)
    private var currentTransport: DecoderTransport? = null
    private var owner: Lease? = null
    @Synchronized fun transport(stamp: DecoderTransport?) {
        if (currentTransport != stamp) { owner = null; currentTransport = stamp }
    }
    @Synchronized fun attach(stamp: DecoderTransport): Lease? {
        if (stamp != currentTransport) return null
        return Lease(stamp).also { owner = it }
    }
    @Synchronized fun ready(stamp: DecoderTransport) = currentTransport == stamp && owner != null
    @Synchronized fun detach(lease: Lease?) { if (owner === lease) owner = null }
    @Synchronized fun run(lease: Lease, action: () -> Unit) { if (lease === owner) action() }
}

internal data class AssistTicket(val epoch: Long, val attempt: Long, val challenge: Long)
internal class AssistPromptFence {
    private var newest: AssistTicket? = null
    var active: AssistTicket? = null
        private set
    fun accept(t: AssistTicket): Boolean {
        if (t.epoch <= 0 || t.attempt <= 0 || t.challenge <= 0) return false
        if (active == t) return true
        val n = newest
        if (n != null && (t.epoch < n.epoch || t.epoch == n.epoch &&
                (t.attempt < n.attempt || t.attempt == n.attempt && t.challenge <= n.challenge))) return false
        newest = t; active = t
        return true
    }
    fun clear() { active = null }
    fun current(t: AssistTicket?) = t != null && t == active
}
