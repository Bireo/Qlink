package io.qlink.viewer

/** Original recording authorization and native transport are inseparable. Closing
 * an old recorder never revokes a replacement; only a new lease may submit PCM. */
internal class MicCaptureGate(
    private val nativeSet: (DecoderTransport, Long, Boolean) -> Int,
) {
    internal data class Lease(val stamp: DecoderTransport, val token: Long)
    private var transport: DecoderTransport? = null
    private var serial = 0L
    private var active: Lease? = null

    @Synchronized fun bind(stamp: DecoderTransport?) {
        if (transport != stamp) { revoke(); transport = stamp }
    }
    @Synchronized fun revoke() {
        val old = active ?: return
        active = null
        nativeSet(old.stamp, old.token, false)
    }
    @Synchronized fun begin(stamp: DecoderTransport): Lease? {
        if (stamp != transport || stamp.epoch <= 0 || stamp.attempt <= 0) return null
        revoke()
        // Never let a failed arm request masquerade as enabled recording.
        val next = Lease(stamp, ++serial)
        if (nativeSet(stamp, next.token, true) != 0) return null
        active = next
        return next
    }
    @Synchronized fun current(lease: Lease): Boolean = active == lease && transport == lease.stamp
    @Synchronized fun end(lease: Lease) { if (current(lease)) revoke() }

    /** Linearize local consent changes with the nonblocking native submit. The
     * native producer AND queue consumer also validate epoch/attempt/generation. */
    @Synchronized fun send(
        lease: Lease,
        stillAllowed: () -> Boolean,
        pcm: ShortArray,
        transmit: (DecoderTransport, Long, ShortArray) -> Int,
    ): Int {
        if (!current(lease) || !stillAllowed()) return 1
        return transmit(lease.stamp, lease.token, pcm)
    }
}


/** The owner cancellation is always checked separately on every read. Avoid
 * repeated OS permission calls on idle/partial reads; a full PCM submission
 * must still take a fresh OS permission receipt, regardless of this cache. */
internal class MicPermissionPolling(
    private val nowMs: () -> Long,
    private val check: () -> Boolean,
) {
    private var last: Long? = null
    private var allowed = false
    private fun refresh(now: Long): Boolean {
        allowed = check()
        last = now
        return allowed
    }
    fun beforeRead(): Boolean {
        val now = nowMs()
        val previous = last
        return if (previous == null || now < previous || now - previous >= 100L) refresh(now) else allowed
    }
    fun beforeSubmit(): Boolean = refresh(nowMs())
}

internal enum class MicPumpExit { REVOKED, READ_FAILED, TRANSPORT_CHANGED, SEND_FAILED }

/** Exactly 20ms@48kHz per packet regardless of HAL short reads. Nonblocking
 * read with a cancellable wait means the retiring coroutine never has to wait
 * behind a long blocking HAL read. Buffers are private to this recording. */
internal suspend fun pumpMicPcm(
    inputChannels: Int,
    allowed: () -> Boolean,
    read: (ShortArray, Int, Int) -> Int,
    waitForData: suspend () -> Unit,
    submit: (ShortArray) -> Int,
): MicPumpExit {
    require(inputChannels == 1 || inputChannels == 2)
    val input = ShortArray(960 * inputChannels)
    val stereo = if (inputChannels == 1) ShortArray(1920) else input
    var size = 0
    var failedSends = 0
    while (allowed()) {
        val remaining = input.size - size
        val n = read(input, size, remaining)
        if (!allowed()) return MicPumpExit.REVOKED
        if (n < 0 || n > remaining) return MicPumpExit.READ_FAILED
        if (n == 0) {
            waitForData()
            continue
        }
        size += n
        if (size < input.size) continue
        if (inputChannels == 1) {
            for (i in input.indices) {
                stereo[2 * i] = input[i]
                stereo[2 * i + 1] = input[i]
            }
        }
        if (!allowed()) return MicPumpExit.REVOKED
        when (val status = submit(stereo)) {
            0 -> failedSends = 0
            1 -> return MicPumpExit.TRANSPORT_CHANGED
            else -> {
                // A full native lane may transiently reject a packet. Never
                // count it as sent; stop after sustained failure (~1s PCM).
                check(status < 0) { "Unexpected native mic status" }
                if (++failedSends >= 50) return MicPumpExit.SEND_FAILED
            }
        }
        size = 0
    }
    return MicPumpExit.REVOKED
}
