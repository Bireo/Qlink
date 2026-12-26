package io.qlink.viewer

import android.media.MediaCodec
import android.media.MediaCodecList
import android.media.MediaFormat
import android.os.Build
import android.os.SystemClock
import android.util.Log
import android.view.Surface
import java.nio.ByteBuffer
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong

/**
 * Zero-copy hardware H.264 decoder bound directly to Android Surface / TextureView.
 * - Defers MediaCodec creation until the first valid SPS + PPS + IDR arrives so MediaFormat
 *   carries exact stream resolution, csd-0/csd-1 parameter sets, and a sized KEY_MAX_INPUT_SIZE.
 * - Never drops oversized 1440P/4K IDRs: splits multi-NAL packets or uses BUFFER_FLAG_PARTIAL_FRAME.
 * - Includes a 1.2s startup watchdog that automatically falls back from vendor low-latency keys
 *   (e.g. Qualcomm c2.qti.avc.decoder stalls) to standard hardware and finally software AVC.
 */
typealias VideoSurfaceDecoder = H264SurfaceDecoder

class H264SurfaceDecoder(
    private val surface: Surface,
    private val releaseSurfaceOnStop: Boolean = false,
    private val onNeedIdr: (() -> Unit)? = null,
    private val onFirstFrameRendered: (() -> Unit)? = null,
    private val onVideoAspectChanged: ((Float) -> Unit)? = null,
    private val onRequestCodecFallback: ((Int, Int, String) -> Unit)? = null,
    private val onDecodePresent: ((Float, Float) -> Unit)? = null,
) {
    private data class QueuedFrame(
        val annexB: ByteArray,
        val keyframe: Boolean,
        val rtpTs90k: Int,
        val codecType: Int = CODEC_H264,
    )

    private data class AnnexBScan(
        val vps: ByteArray?, // raw HEVC VPS without start code (null for H.264)
        val sps: ByteArray?, // raw NAL without start code
        val pps: ByteArray?, // raw NAL without start code
        val hasIdr: Boolean,
        val nalRanges: List<Pair<Int, Int>>, // (nalStartWithoutStartCode, nalEndExclusive)
    )

    private var codec: MediaCodec? = null
    private var activeCodecType: Int = CODEC_H264
    private var codecProfile: Int = PROFILE_HW_LOW_LATENCY
    @Volatile
    private var firstIdrSubmittedMs: Long = 0L
    @Volatile
    private var hevcFallbackRequested: Boolean = false
    private var lastHevcFallbackReqMs: Long = 0L
    private var consecutiveSubmitFailures: Int = 0
    private var consecutiveInitFailures: Int = 0
    @Volatile
    private var receivedAnyFrame: Boolean = false
    @Volatile
    private var lastOutputRenderedMs: Long = 0L
    @Volatile
    private var lastFrameSubmittedMs: Long = 0L
    @Volatile
    private var framesSubmittedSinceOutput: Int = 0
    private var midSessionStallCount: Int = 0
    private var configuredHevcSps: ByteArray? = null

    @Volatile
    private var waitingKeyframe = true
    @Volatile
    private var notifiedFirstFrame = false
    private var lastIdrReqMs = 0L
    private var cachedVps: ByteArray? = null
    private var cachedSps: ByteArray? = null
    private var cachedPps: ByteArray? = null
    private var configuredWidth: Int = 0
    private var configuredHeight: Int = 0
    private var hasOutputFormatAspect: Boolean = false

    private val queueLock = Object()
    private val codecFlushLock = Object()
    // 3 帧低延迟微队列：遇关键帧清空旧帧保最新，队满非关键帧安全清空并请求 IDR，绝不喂入断链 P 帧
    private val pendingQueue = KeyframeQueue<QueuedFrame>(3)
    private val running = AtomicBoolean(false)
    private val surfaceReleased = AtomicBoolean(false)
    // 工作线程世代号与退出释放开关：防止 start() 重启时旧工作线程 finally 误释放新会话共享 Surface
    private val workerGen = AtomicLong(0L)
    private val allowSurfaceReleaseOnExit = AtomicBoolean(true)
    private var workerThread: Thread? = null
    @Volatile
    private var outputThread: Thread? = null
    private var lastPtsUs = 0L
    private val submitTimeNsRing = LongArray(64)
    private val submitPtsUsRing = LongArray(64)
    private var submitRingPos = 0

    private fun releaseSurfaceIfOwned() {
        if (releaseSurfaceOnStop && surfaceReleased.compareAndSet(false, true)) {
            runCatching { surface.release() }
        }
    }

    @Volatile
    var videoAspect: Float = 16f / 9f
        private set

    fun start(width: Int = 1920, height: Int = 1080) {
        // NEVER release the brand-new Surface inside start()! Only stop prior threads if restarted.
        stopInternal(releaseSurface = false)
        if (workerThread?.isAlive == true || outputThread?.isAlive == true || !surface.isValid) return
        synchronized(queueLock) {
            codec = null
            activeCodecType = CODEC_H264
            codecProfile = PROFILE_HW_LOW_LATENCY
            firstIdrSubmittedMs = 0L
            hevcFallbackRequested = false
            lastHevcFallbackReqMs = 0L
            consecutiveSubmitFailures = 0
            consecutiveInitFailures = 0
            receivedAnyFrame = false
            lastOutputRenderedMs = 0L
            lastFrameSubmittedMs = 0L
            framesSubmittedSinceOutput = 0
            midSessionStallCount = 0
            configuredHevcSps = null
            waitingKeyframe = true
            notifiedFirstFrame = false
            cachedVps = null
            cachedSps = null
            cachedPps = null
            configuredWidth = width.coerceAtLeast(320)
            configuredHeight = height.coerceAtLeast(240)
            hasOutputFormatAspect = false
            lastIdrReqMs = 0L
            lastPtsUs = 0L
            pendingQueue.clear()
        }
        allowSurfaceReleaseOnExit.set(true)
        running.set(true)
        val myGen = workerGen.incrementAndGet()
        workerThread = Thread({
            try {
                decodeLoop()
            } finally {
                if (workerGen.get() == myGen) {
                    running.set(false)
                    teardownCodec()
                    if (allowSurfaceReleaseOnExit.get()) {
                        releaseSurfaceIfOwned()
                    }
                }
            }
        }, "qlink-h264-in").apply {
            priority = Thread.MAX_PRIORITY
            isDaemon = true
            start()
        }
    }

    private fun spawnOutputThread(mc: MediaCodec) {
        val prev = outputThread
        if (prev != null && prev.isAlive) {
            runCatching { prev.join(150) }
        }
        outputThread = Thread({
            outputLoop(mc)
        }, "qlink-h264-out").apply {
            priority = Thread.MAX_PRIORITY
            isDaemon = true
            start()
        }
    }

    private fun teardownCodec() {
        val mc = synchronized(queueLock) {
            val c = codec
            codec = null
            c
        }
        val outT = outputThread
        outputThread = null
        // Wake outputLoop quickly without blocking behind dequeueOutputBuffer timeout
        if (outT != null && outT !== Thread.currentThread() && outT.isAlive) {
            outT.interrupt()
            runCatching { outT.join(250) }
        }
        if (mc != null) {
            synchronized(codecFlushLock) {
                runCatching { mc.stop() }
                runCatching { mc.release() }
            }
        }
    }

    private fun findSoftwareAvcName(): String? {
        return runCatching {
            val infos = MediaCodecList(MediaCodecList.ALL_CODECS).codecInfos
            infos.firstOrNull { info ->
                !info.isEncoder &&
                    info.supportedTypes.any { it.equals(MediaFormat.MIMETYPE_VIDEO_AVC, ignoreCase = true) } &&
                    (info.name.startsWith("c2.android.", ignoreCase = true) ||
                        info.name.startsWith("OMX.google.", ignoreCase = true) ||
                        (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q && info.isSoftwareOnly))
            }?.name
        }.getOrNull()
    }

    private fun createAndStartCodec(
        codecType: Int,
        width: Int,
        height: Int,
        vpsRaw: ByteArray?,
        spsRaw: ByteArray?,
        ppsRaw: ByteArray?,
        minInputBytes: Int,
        startProfile: Int,
    ): Pair<MediaCodec, Int>? {
        if (!surface.isValid || !running.get()) return null
        val isHevc = (codecType == CODEC_HEVC)
        val mime = if (isHevc) MediaFormat.MIMETYPE_VIDEO_HEVC else MediaFormat.MIMETYPE_VIDEO_AVC
        // 5-level observable degradation chain:
        // HEVC tries HW_LOW_LATENCY -> HW_COMPAT, then delegates fallback to H.264 (never SW HEVC).
        val maxProfile = if (isHevc) PROFILE_HW_COMPAT else PROFILE_SW_COMPAT
        val profiles = (startProfile..maxProfile).toList()
        for (profile in profiles) {
            var candidate: MediaCodec? = null
            try {
                val w = width.coerceIn(320, 4096)
                val h = height.coerceIn(240, 4096)
                val format = MediaFormat.createVideoFormat(mime, w, h)
                val maxInput = maxOf(w * h, minInputBytes * 2, 4 * 1024 * 1024)
                format.setInteger(MediaFormat.KEY_MAX_INPUT_SIZE, maxInput)
                // Only declare 4K adaptive max bounds on the primary HW low-latency profile;
                // compatibility & software AVC fallback profiles use exact coded dimensions so
                // devices with 1080p/2K decoder limits never reject configure() or stall on frame 0!
                if (profile == PROFILE_HW_LOW_LATENCY) {
                    format.setInteger(MediaFormat.KEY_MAX_WIDTH, maxOf(w, 3840))
                    format.setInteger(MediaFormat.KEY_MAX_HEIGHT, maxOf(h, 2160))
                }
                if (isHevc) {
                    // Android MediaCodec HEVC spec requires combined VPS+SPS+PPS in single "csd-0"
                    if (vpsRaw != null && spsRaw != null && ppsRaw != null) {
                        val csd = ByteArray(12 + vpsRaw.size + spsRaw.size + ppsRaw.size)
                        var p = 0
                        csd[p++] = 0; csd[p++] = 0; csd[p++] = 0; csd[p++] = 1
                        System.arraycopy(vpsRaw, 0, csd, p, vpsRaw.size); p += vpsRaw.size
                        csd[p++] = 0; csd[p++] = 0; csd[p++] = 0; csd[p++] = 1
                        System.arraycopy(spsRaw, 0, csd, p, spsRaw.size); p += spsRaw.size
                        csd[p++] = 0; csd[p++] = 0; csd[p++] = 0; csd[p++] = 1
                        System.arraycopy(ppsRaw, 0, csd, p, ppsRaw.size)
                        format.setByteBuffer("csd-0", ByteBuffer.wrap(csd))
                    }
                } else {
                    if (spsRaw != null) {
                        format.setByteBuffer("csd-0", ByteBuffer.wrap(withStartCode(spsRaw)))
                    }
                    if (ppsRaw != null) {
                        format.setByteBuffer("csd-1", ByteBuffer.wrap(withStartCode(ppsRaw)))
                    }
                }
                if (profile == PROFILE_HW_LOW_LATENCY) {
                    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                        format.setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
                    }
                    format.setInteger("vendor.qti-ext-dec-low-latency.enable", 1)
                    format.setInteger("vendor.rtc-ext-dec-low-latency.enable", 1)
                    format.setInteger(MediaFormat.KEY_PRIORITY, 0)
                }
                val mc = if (profile == PROFILE_SW_COMPAT) {
                    val swName = findSoftwareAvcName() ?: continue
                    MediaCodec.createByCodecName(swName)
                } else if (isHevc) {
                    val hwHevc = CodecCapabilityProbe.findHardwareHevcDecoderName() ?: continue
                    MediaCodec.createByCodecName(hwHevc)
                } else {
                    MediaCodec.createDecoderByType(mime)
                }
                candidate = mc
                mc.configure(format, surface, null, 0)
                mc.start()
                Log.i("QlinkDecoder", "Started decoder mime=$mime profile=$profile ${w}x${h}")
                return mc to profile
            } catch (e: Exception) {
                Log.w("QlinkDecoder", "Decoder profile=$profile mime=$mime failed: ${e.message}")
                candidate?.let { runCatching { it.release() } }
            }
        }
        return null
    }

    @Synchronized
    private fun triggerIdrThrottled(force: Boolean = false) {
        val now = SystemClock.elapsedRealtime()
        if (force || now - lastIdrReqMs > 300L) {
            lastIdrReqMs = now
            onNeedIdr?.invoke()
        }
    }

    fun hasReceivedFrames(): Boolean = receivedAnyFrame

    fun hasRenderedFirstFrame(): Boolean = notifiedFirstFrame

    /**
     * Non-blocking enqueue safe to call directly from JNI / Tokio threads.
     * Drops stale P-frames on backpressure and fast-forwards immediately to fresh IDR keyframes.
     */
    fun decodeFrame(annexB: ByteArray, keyframe: Boolean, rtpTs90k: Int, codecType: Int = CODEC_H264) {
        if (!running.get() || annexB.isEmpty()) return
        receivedAnyFrame = true
        // Trust Rust's already-parsed keyframe flag to avoid full O(N) Annex-B byte scanning on every P-frame.
        val independent = keyframe
        var dropped = false
        synchronized(queueLock) {
            if (!running.get()) return
            dropped = !pendingQueue.offer(QueuedFrame(annexB, independent, rtpTs90k, codecType), independent)
            queueLock.notifyAll()
        }
        if (dropped) {
            triggerIdrThrottled()
        }
    }

    private fun decodeLoop() {
        while (running.get()) {
            // Check 1.2s startup + mid-session 0-FPS stall watchdog (5-level observable degradation chain):
            // HW_HEVC_LL -> HW_HEVC_STD -> CodecFallback(H264) -> HW_AVC_LL -> HW_AVC_STD -> SW_AVC
            val activeMc = synchronized(queueLock) { codec }
            val nowMs = SystemClock.elapsedRealtime()
            if (activeMc != null && !notifiedFirstFrame && firstIdrSubmittedMs > 0L) {
                val stalledMs = nowMs - firstIdrSubmittedMs
                if (stalledMs >= 900L) {
                    if (activeCodecType == CODEC_HEVC && codecProfile >= PROFILE_HW_COMPAT) {
                        if (!hevcFallbackRequested || nowMs - lastHevcFallbackReqMs >= 1000L) {
                            hevcFallbackRequested = true
                            lastHevcFallbackReqMs = nowMs
                            firstIdrSubmittedMs = 0L
                            waitingKeyframe = true
                            teardownCodec()
                            onRequestCodecFallback?.invoke(CODEC_HEVC, CODEC_H264, "android_hevc_watchdog_900ms")
                            triggerIdrThrottled(force = true)
                        }
                    } else if (codecProfile < PROFILE_SW_COMPAT) {
                        codecProfile += 1
                        firstIdrSubmittedMs = 0L
                        waitingKeyframe = true
                        teardownCodec()
                        triggerIdrThrottled(force = true)
                    }
                }
            } else if (activeMc != null && notifiedFirstFrame && framesSubmittedSinceOutput >= 6 && lastFrameSubmittedMs > 0L) {
                // Mid-session 0-FPS / static-screen self-heal watchdog: catches driver stalls after first frame rendered!
                val sinceOutMs = nowMs - maxOf(lastOutputRenderedMs, firstIdrSubmittedMs)
                val activeInputRecent = (nowMs - lastFrameSubmittedMs) < 1500L
                if (activeInputRecent && sinceOutMs >= 1000L) {
                    framesSubmittedSinceOutput = 0
                    lastOutputRenderedMs = nowMs
                    midSessionStallCount += 1
                    if (midSessionStallCount >= 2) {
                        midSessionStallCount = 0
                        if (activeCodecType == CODEC_HEVC && codecProfile >= PROFILE_HW_COMPAT && !hevcFallbackRequested) {
                            hevcFallbackRequested = true
                            lastHevcFallbackReqMs = nowMs
                            teardownCodec()
                            waitingKeyframe = true
                            onRequestCodecFallback?.invoke(CODEC_HEVC, CODEC_H264, "android_hevc_midsession_stall")
                            triggerIdrThrottled(force = true)
                        } else {
                            if (codecProfile < PROFILE_SW_COMPAT) codecProfile += 1
                            teardownCodec()
                            waitingKeyframe = true
                            triggerIdrThrottled(force = true)
                        }
                    } else {
                        synchronized(codecFlushLock) {
                            runCatching { activeMc.flush() }
                        }
                        waitingKeyframe = true
                        triggerIdrThrottled(force = true)
                    }
                }
            }

            val item: QueuedFrame? = synchronized(queueLock) {
                if (running.get() && pendingQueue.isEmpty()) {
                    try {
                        queueLock.wait(25)
                    } catch (_: InterruptedException) {
                        return
                    }
                }
                if (!running.get()) null else pendingQueue.pollFirst()
            }
            if (item == null) continue
            processFrame(item)
        }
    }

    private fun outputLoop(mc: MediaCodec) {
        val info = MediaCodec.BufferInfo()
        while (running.get() && !Thread.currentThread().isInterrupted) {
            val activeNow = synchronized(queueLock) { codec === mc }
            if (!activeNow) break

            val firstIdx = synchronized(codecFlushLock) {
                if (!running.get() || Thread.currentThread().isInterrupted) return
                runCatching { mc.dequeueOutputBuffer(info, 2_000L) }.getOrDefault(-1)
            }
            if (firstIdx == MediaCodec.INFO_TRY_AGAIN_LATER) {
                continue
            }
            if (firstIdx >= 0) {
                // Drain any additional ready outputs and render ONLY the newest decoded frame immediately!
                var newestIdx = firstIdx
                while (running.get() && !Thread.currentThread().isInterrupted) {
                    val nextIdx = synchronized(codecFlushLock) {
                        if (!running.get()) -1
                        else runCatching { mc.dequeueOutputBuffer(info, 0) }.getOrDefault(-1)
                    }
                    if (nextIdx >= 0) {
                        synchronized(codecFlushLock) {
                            runCatching { mc.releaseOutputBuffer(newestIdx, false) }
                        }
                        newestIdx = nextIdx
                    } else if (nextIdx == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED) {
                        handleOutputFormatChanged(mc)
                    } else {
                        break
                    }
                }
                val decodedNowNs = System.nanoTime()
                var matchedSubmitNs = 0L
                val outPts = info.presentationTimeUs
                synchronized(queueLock) {
                    for (i in submitPtsUsRing.indices) {
                        if (submitPtsUsRing[i] == outPts) {
                            matchedSubmitNs = submitTimeNsRing[i]
                            break
                        }
                    }
                }
                val renderStartNs = System.nanoTime()
                synchronized(codecFlushLock) {
                    if (running.get()) {
                        runCatching { mc.releaseOutputBuffer(newestIdx, true) }
                    }
                }
                val afterRenderNs = System.nanoTime()
                if (matchedSubmitNs > 0L && decodedNowNs >= matchedSubmitNs) {
                    val decMs = ((decodedNowNs - matchedSubmitNs) / 1_000_000.0).toFloat().coerceIn(0.1f, 200f)
                    val presentMs = ((afterRenderNs - renderStartNs) / 1_000_000.0).toFloat().coerceIn(0.1f, 100f)
                    onDecodePresent?.invoke(decMs, presentMs)
                }
                lastOutputRenderedMs = SystemClock.elapsedRealtime()
                framesSubmittedSinceOutput = 0
                midSessionStallCount = 0
                if (!notifiedFirstFrame) {
                    notifiedFirstFrame = true
                    Log.i("QlinkDecoder", "First video frame rendered (${configuredWidth}x${configuredHeight}, codec=$activeCodecType, profile=$codecProfile)")
                    onFirstFrameRendered?.invoke()
                }
            } else if (firstIdx == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED) {
                handleOutputFormatChanged(mc)
            }
        }
    }

    private fun handleOutputFormatChanged(mc: MediaCodec) {
        runCatching {
            val fmt = mc.outputFormat
            val hasCropX = fmt.containsKey("crop-right") && fmt.containsKey("crop-left")
            val hasCropY = fmt.containsKey("crop-bottom") && fmt.containsKey("crop-top")
            val rawW = if (hasCropX) {
                fmt.getInteger("crop-right") - fmt.getInteger("crop-left") + 1
            } else {
                fmt.getInteger(MediaFormat.KEY_WIDTH)
            }
            val rawH = if (hasCropY) {
                fmt.getInteger("crop-bottom") - fmt.getInteger("crop-top") + 1
            } else {
                fmt.getInteger(MediaFormat.KEY_HEIGHT)
            }
            val w = rawW
            val h = if (!hasCropY && rawH > 16 && rawH % 16 == 0) {
                val unpaddedH = rawH - 8
                val rawAspect = rawW.toFloat() / rawH.toFloat()
                val unpaddedAspect = rawW.toFloat() / unpaddedH.toFloat()
                val sixteenNine = 16f / 9f
                val matchesUnpadded16x9 = kotlin.math.abs(unpaddedAspect - sixteenNine) < 0.004f &&
                    kotlin.math.abs(rawAspect - sixteenNine) > 0.008f
                val matchesConfigured = configuredWidth == rawW && configuredHeight == unpaddedH
                if (matchesUnpadded16x9 || matchesConfigured) unpaddedH else rawH
            } else {
                rawH
            }
            if (w > 0 && h > 0) {
                configuredWidth = w
                configuredHeight = h
                hasOutputFormatAspect = true
                updateAspectIfChanged(w, h)
            }
        }
    }

    private fun updateAspectIfChanged(w: Int, h: Int) {
        if (w <= 0 || h <= 0) return
        val nextAspect = w.toFloat() / h.toFloat()
        if (kotlin.math.abs(videoAspect - nextAspect) > 0.005f) {
            videoAspect = nextAspect
            onVideoAspectChanged?.invoke(nextAspect)
        }
    }

    private fun scanAnnexB(data: ByteArray, isHevc: Boolean): AnnexBScan {
        var frameVps: ByteArray? = null
        var frameSps: ByteArray? = null
        var framePps: ByteArray? = null
        var hasIdr = false
        val starts = ArrayList<Pair<Int, Int>>(8)
        var i = 0
        while (i + 3 <= data.size) {
            if (data[i].toInt() == 0 && data[i + 1].toInt() == 0) {
                if (i + 4 <= data.size && data[i + 2].toInt() == 0 && data[i + 3].toInt() == 1) {
                    starts.add(i to (i + 4))
                    i += 4
                    continue
                } else if (data[i + 2].toInt() == 1) {
                    starts.add(i to (i + 3))
                    i += 3
                    continue
                }
            }
            i += 1
        }
        val nalRanges = ArrayList<Pair<Int, Int>>(starts.size)
        for (idx in starts.indices) {
            val s = starts[idx].second
            val e = if (idx + 1 < starts.size) starts[idx + 1].first else data.size
            if (s >= e) continue
            nalRanges.add(s to e)
            if (isHevc) {
                when ((data[s].toInt() shr 1) and 0x3F) {
                    32 -> {
                        val nal = data.copyOfRange(s, e)
                        frameVps = nal
                        cachedVps = nal
                    }
                    33 -> {
                        val nal = data.copyOfRange(s, e)
                        frameSps = nal
                        cachedSps = nal
                    }
                    34 -> {
                        val nal = data.copyOfRange(s, e)
                        framePps = nal
                        cachedPps = nal
                    }
                    in 16..21 -> hasIdr = true // HEVC IRAP (BLA / IDR / CRA)
                }
            } else {
                when (data[s].toInt() and 0x1F) {
                    7 -> {
                        val nal = data.copyOfRange(s, e)
                        frameSps = nal
                        cachedSps = nal
                    }
                    8 -> {
                        val nal = data.copyOfRange(s, e)
                        framePps = nal
                        cachedPps = nal
                    }
                    5 -> hasIdr = true
                }
            }
        }
        return AnnexBScan(
            vps = if (isHevc) (frameVps ?: cachedVps) else null,
            sps = frameSps ?: cachedSps,
            pps = framePps ?: cachedPps,
            hasIdr = hasIdr,
            nalRanges = nalRanges,
        )
    }

    private fun withStartCode(rawNal: ByteArray): ByteArray {
        val out = ByteArray(4 + rawNal.size)
        out[0] = 0; out[1] = 0; out[2] = 0; out[3] = 1
        System.arraycopy(rawNal, 0, out, 4, rawNal.size)
        return out
    }

    private fun prependParamSets(data: ByteArray, scan: AnnexBScan, isHevc: Boolean): ByteArray {
        if (isHevc) {
            var hasVps = false
            var hasSps = false
            var hasPps = false
            for ((s, _) in scan.nalRanges) {
                when ((data[s].toInt() shr 1) and 0x3F) {
                    32 -> hasVps = true
                    33 -> hasSps = true
                    34 -> hasPps = true
                }
            }
            val vps = scan.vps; val sps = scan.sps; val pps = scan.pps
            if (scan.hasIdr && (!hasVps || !hasSps || !hasPps) && vps != null && sps != null && pps != null) {
                val out = ByteArray(12 + vps.size + sps.size + pps.size + data.size)
                var pos = 0
                out[pos++] = 0; out[pos++] = 0; out[pos++] = 0; out[pos++] = 1
                System.arraycopy(vps, 0, out, pos, vps.size); pos += vps.size
                out[pos++] = 0; out[pos++] = 0; out[pos++] = 0; out[pos++] = 1
                System.arraycopy(sps, 0, out, pos, sps.size); pos += sps.size
                out[pos++] = 0; out[pos++] = 0; out[pos++] = 0; out[pos++] = 1
                System.arraycopy(pps, 0, out, pos, pps.size); pos += pps.size
                System.arraycopy(data, 0, out, pos, data.size)
                return out
            }
            return data
        }
        var hasSpsInFrame = false
        var hasPpsInFrame = false
        for ((s, _) in scan.nalRanges) {
            when (data[s].toInt() and 0x1F) {
                7 -> hasSpsInFrame = true
                8 -> hasPpsInFrame = true
            }
        }
        val sps = scan.sps
        val pps = scan.pps
        if (scan.hasIdr && (!hasSpsInFrame || !hasPpsInFrame) && sps != null && pps != null) {
            val out = ByteArray(8 + sps.size + pps.size + data.size)
            var pos = 0
            out[pos++] = 0; out[pos++] = 0; out[pos++] = 0; out[pos++] = 1
            System.arraycopy(sps, 0, out, pos, sps.size); pos += sps.size
            out[pos++] = 0; out[pos++] = 0; out[pos++] = 0; out[pos++] = 1
            System.arraycopy(pps, 0, out, pos, pps.size); pos += pps.size
            System.arraycopy(data, 0, out, pos, data.size)
            return out
        }
        return data
    }

    private fun nextMonotonicPtsUs(): Long {
        val nowUs = System.nanoTime() / 1000L
        val pts = if (nowUs > lastPtsUs) nowUs else lastPtsUs + 1L
        lastPtsUs = pts
        return pts
    }

    private fun ensureCodecStarted(codecType: Int, scan: AnnexBScan, payloadBytes: Int): MediaCodec? {
        synchronized(queueLock) {
            codec?.let { return it }
        }
        val isHevc = (codecType == CODEC_HEVC)
        val sps = scan.sps
        val pps = scan.pps
        if (!scan.hasIdr || sps == null || pps == null || (isHevc && scan.vps == null)) {
            return null
        }
        val parsedDims = if (isHevc) null else parseSpsDimensions(sps)
        val (w, h) = parsedDims ?: (configuredWidth.coerceAtLeast(1920) to configuredHeight.coerceAtLeast(1080))
        configuredWidth = w
        configuredHeight = h
        // Never overwrite a real MediaCodec output aspect with stale fallback configuredWidth/Height on mid-session SPS reconfig.
        if (parsedDims != null || !hasOutputFormatAspect) {
            updateAspectIfChanged(w, h)
        }

        val created = createAndStartCodec(
            codecType = codecType,
            width = w,
            height = h,
            vpsRaw = scan.vps,
            spsRaw = sps,
            ppsRaw = pps,
            minInputBytes = payloadBytes,
            startProfile = codecProfile,
        )
        if (created == null) {
            if (isHevc && !hevcFallbackRequested) {
                hevcFallbackRequested = true
                lastHevcFallbackReqMs = SystemClock.elapsedRealtime()
                onRequestCodecFallback?.invoke(CODEC_HEVC, CODEC_H264, "android_hevc_init_failed")
            }
            return null
        }

        val (mc, usedProfile) = created
        synchronized(queueLock) {
            if (!running.get()) {
                runCatching { mc.stop(); mc.release() }
                return null
            }
            codec = mc
            activeCodecType = codecType
            codecProfile = usedProfile
            firstIdrSubmittedMs = 0L
            configuredHevcSps = if (isHevc) sps.copyOf() else null
        }
        spawnOutputThread(mc)
        return mc
    }

    private fun queueBufferChunks(
        mc: MediaCodec,
        bytes: ByteArray,
        offset: Int,
        len: Int,
        pts: Long,
        flags: Int,
        preIdx: Int = -1,
        preBuf: ByteBuffer? = null,
        moreSlicesInFrame: Boolean = false,
    ): Boolean {
        var pos = offset
        val end = offset + len
        var nextIdx = preIdx
        var nextBuf = preBuf
        while (pos < end && running.get()) {
            val inIdx: Int
            val buf: ByteBuffer
            if (nextIdx >= 0 && nextBuf != null) {
                inIdx = nextIdx
                buf = nextBuf
                nextIdx = -1
                nextBuf = null
            } else {
                inIdx = mc.dequeueInputBuffer(12_000)
                if (inIdx < 0) return false
                buf = mc.getInputBuffer(inIdx) ?: return false
                buf.clear()
            }
            val cap = buf.capacity()
            if (cap <= 0) return false
            val remaining = end - pos
            val chunk = minOf(remaining, cap)
            buf.put(bytes, pos, chunk)
            pos += chunk
            val isPartial = (pos < end) || moreSlicesInFrame
            val chunkFlags = if (isPartial) {
                flags or MediaCodec.BUFFER_FLAG_PARTIAL_FRAME
            } else {
                flags
            }
            mc.queueInputBuffer(inIdx, 0, chunk, pts, chunkFlags)
        }
        return pos >= end
    }

    private fun submitPayloadToCodec(mc: MediaCodec, payload: ByteArray, isIdr: Boolean, isHevc: Boolean): Boolean {
        val inIdx = mc.dequeueInputBuffer(12_000)
        if (inIdx < 0) return false
        val buf = mc.getInputBuffer(inIdx) ?: return false
        buf.clear()
        val cap = buf.capacity()
        val framePts = nextMonotonicPtsUs()
        synchronized(queueLock) {
            val slot = submitRingPos and 63
            submitPtsUsRing[slot] = framePts
            submitTimeNsRing[slot] = System.nanoTime()
            submitRingPos++
        }
        if (payload.size <= cap) {
            buf.put(payload)
            val flags = if (isIdr) MediaCodec.BUFFER_FLAG_KEY_FRAME else 0
            mc.queueInputBuffer(inIdx, 0, payload.size, framePts, flags)
            return true
        }
        val scan = scanAnnexB(payload, isHevc)
        if (scan.nalRanges.isEmpty()) {
            val flags = if (isIdr) MediaCodec.BUFFER_FLAG_KEY_FRAME else 0
            return queueBufferChunks(mc, payload, 0, payload.size, framePts, flags, preIdx = inIdx, preBuf = buf)
        }
        var reusedIdx = inIdx
        var reusedBuf: ByteBuffer? = buf
        val lastPictureIdx = scan.nalRanges.indexOfLast { (s, _) ->
            if (isHevc) {
                val t = (payload[s].toInt() shr 1) and 0x3F
                t != 32 && t != 33 && t != 34
            } else {
                val t = payload[s].toInt() and 0x1F
                t != 7 && t != 8
            }
        }
        for (idx in scan.nalRanges.indices) {
            val (s, e) = scan.nalRanges[idx]
            val nalBytes = withStartCode(payload.copyOfRange(s, e))
            val isConfig: Boolean
            val flags: Int
            if (isHevc) {
                val nalType = (payload[s].toInt() shr 1) and 0x3F
                isConfig = (nalType == 32 || nalType == 33 || nalType == 34)
                flags = when (nalType) {
                    32, 33, 34 -> MediaCodec.BUFFER_FLAG_CODEC_CONFIG
                    in 16..21 -> MediaCodec.BUFFER_FLAG_KEY_FRAME
                    else -> 0
                }
            } else {
                val nalType = payload[s].toInt() and 0x1F
                isConfig = (nalType == 7 || nalType == 8)
                flags = when (nalType) {
                    7, 8 -> MediaCodec.BUFFER_FLAG_CODEC_CONFIG
                    5 -> MediaCodec.BUFFER_FLAG_KEY_FRAME
                    else -> 0
                }
            }
            val moreInFrame = !isConfig && lastPictureIdx >= 0 && idx < lastPictureIdx
            val ok = queueBufferChunks(
                mc = mc,
                bytes = nalBytes,
                offset = 0,
                len = nalBytes.size,
                pts = framePts,
                flags = flags,
                preIdx = reusedIdx,
                preBuf = reusedBuf,
                moreSlicesInFrame = moreInFrame,
            )
            reusedIdx = -1
            reusedBuf = null
            if (!ok) return false
        }
        return true
    }

    private fun processFrame(item: QueuedFrame) {
        val isHevc = (item.codecType == CODEC_HEVC)
        // Once HEVC has failed and H.264 fallback was requested, NEVER re-instantiate the broken
        // HEVC decoder on trailing in-flight HEVC frames; keep nudging Host until H.264 arrives!
        if (isHevc && hevcFallbackRequested) {
            val nowMs = SystemClock.elapsedRealtime()
            if (nowMs - lastHevcFallbackReqMs >= 1000L) {
                lastHevcFallbackReqMs = nowMs
                onRequestCodecFallback?.invoke(CODEC_HEVC, CODEC_H264, "android_hevc_fallback_retry")
                triggerIdrThrottled(force = true)
            }
            return
        }
        if (!isHevc && hevcFallbackRequested) {
            hevcFallbackRequested = false
            lastHevcFallbackReqMs = 0L
            consecutiveInitFailures = 0
            consecutiveSubmitFailures = 0
        }
        // Clean mid-session codec switch (e.g. HEVC -> H.264 fallback, even after teardownCodec() set codec = null).
        if (item.codecType != activeCodecType) {
            if (codec != null) teardownCodec()
            activeCodecType = item.codecType
            configuredHevcSps = null
            cachedVps = null
            cachedSps = null
            cachedPps = null
            codecProfile = PROFILE_HW_LOW_LATENCY
            waitingKeyframe = true
            firstIdrSubmittedMs = 0L
            consecutiveInitFailures = 0
            consecutiveSubmitFailures = 0
        }
        val scan = scanAnnexB(item.annexB, isHevc)
        if (waitingKeyframe) {
            if (!scan.hasIdr) {
                triggerIdrThrottled()
                return
            }
            waitingKeyframe = false
        }

        // If SPS resolution/params changed mid-session (e.g. host monitor switch or hot resize),
        // recreate MediaCodec cleanly on IDR for BOTH H.264 and HEVC!
        if (scan.hasIdr && scan.sps != null) {
            if (!isHevc) {
                parseSpsDimensions(scan.sps)?.let { (w, h) ->
                    if (configuredWidth > 0 && configuredHeight > 0 && (w != configuredWidth || h != configuredHeight)) {
                        configuredWidth = w
                        configuredHeight = h
                        teardownCodec()
                    }
                }
            } else {
                val prevHevcSps = configuredHevcSps
                if (prevHevcSps != null && !scan.sps.contentEquals(prevHevcSps)) {
                    configuredHevcSps = null
                    teardownCodec()
                }
            }
        }

        val payload = prependParamSets(item.annexB, scan, isHevc)
        val mc = ensureCodecStarted(item.codecType, scan, payload.size)
        if (mc == null) {
            if (scan.hasIdr) {
                consecutiveInitFailures += 1
                if (consecutiveInitFailures >= 2) {
                    consecutiveInitFailures = 0
                    if (isHevc) {
                        hevcFallbackRequested = true
                        lastHevcFallbackReqMs = SystemClock.elapsedRealtime()
                        onRequestCodecFallback?.invoke(CODEC_HEVC, CODEC_H264, "android_hevc_init_retry_failed")
                    } else if (codecProfile < PROFILE_SW_COMPAT) {
                        codecProfile += 1
                    }
                }
            }
            waitingKeyframe = true
            triggerIdrThrottled()
            return
        }
        consecutiveInitFailures = 0

        runCatching {
            val ok = submitPayloadToCodec(mc, payload, scan.hasIdr, isHevc)
            if (ok) {
                consecutiveSubmitFailures = 0
                val subNow = SystemClock.elapsedRealtime()
                lastFrameSubmittedMs = subNow
                framesSubmittedSinceOutput += 1
                if (scan.hasIdr && firstIdrSubmittedMs == 0L) {
                    firstIdrSubmittedMs = subNow
                }
            } else {
                consecutiveSubmitFailures += 1
                if (consecutiveSubmitFailures >= 3) {
                    consecutiveSubmitFailures = 0
                    if (isHevc && codecProfile >= PROFILE_HW_COMPAT) {
                        hevcFallbackRequested = true
                        lastHevcFallbackReqMs = SystemClock.elapsedRealtime()
                        teardownCodec()
                        onRequestCodecFallback?.invoke(CODEC_HEVC, CODEC_H264, "android_hevc_submit_failed")
                    } else {
                        if (codecProfile < PROFILE_SW_COMPAT) codecProfile += 1
                        teardownCodec()
                    }
                } else {
                    synchronized(codecFlushLock) {
                        runCatching { mc.flush() }
                    }
                }
                waitingKeyframe = true
                triggerIdrThrottled(force = true)
            }
        }.onFailure {
            consecutiveSubmitFailures += 1
            if (consecutiveSubmitFailures >= 3) {
                consecutiveSubmitFailures = 0
                if (isHevc && codecProfile >= PROFILE_HW_COMPAT) {
                    hevcFallbackRequested = true
                    lastHevcFallbackReqMs = SystemClock.elapsedRealtime()
                    teardownCodec()
                    onRequestCodecFallback?.invoke(CODEC_HEVC, CODEC_H264, "android_hevc_submit_exception")
                } else {
                    if (codecProfile < PROFILE_SW_COMPAT) codecProfile += 1
                    teardownCodec()
                }
            } else {
                synchronized(codecFlushLock) {
                    runCatching { mc.flush() }
                }
            }
            waitingKeyframe = true
            triggerIdrThrottled(force = true)
        }
    }

    /**
     * Resets first-frame & keyframe gates when a new/reconnected session reuses the same live TextureView.
     */
    fun resetForNewSession() {
        val activeMc = synchronized(queueLock) {
            pendingQueue.clear()
            waitingKeyframe = true
            notifiedFirstFrame = false
            firstIdrSubmittedMs = 0L
            framesSubmittedSinceOutput = 0
            midSessionStallCount = 0
            hevcFallbackRequested = false
            lastHevcFallbackReqMs = 0L
            consecutiveSubmitFailures = 0
            consecutiveInitFailures = 0
            receivedAnyFrame = false
            hasOutputFormatAspect = false
            lastIdrReqMs = 0L
            codec
        }
        if (activeMc != null) {
            synchronized(codecFlushLock) {
                runCatching { activeMc.flush() }
            }
        }
        triggerIdrThrottled(force = true)
    }

    fun stop() {
        stopInternal(releaseSurface = true)
    }

    private fun stopInternal(releaseSurface: Boolean) {
        allowSurfaceReleaseOnExit.set(releaseSurface)
        running.set(false)
        synchronized(queueLock) {
            pendingQueue.clear()
            queueLock.notifyAll()
        }
        val t = workerThread
        if (t != null && t !== Thread.currentThread()) {
            t.interrupt()
            runCatching { t.join(800) }
        }
        val ot = outputThread
        if (ot != null && ot !== Thread.currentThread()) {
            ot.interrupt()
            runCatching { ot.join(400) }
        }
        if (t?.isAlive != true && ot?.isAlive != true) {
            workerThread = null
            outputThread = null
            codec = null
            if (releaseSurface) {
                releaseSurfaceIfOwned()
            }
        }
    }
}

/**
 * Minimal H.264 Annex-B RBSP Exp-Golomb parser for SPS (NAL 7) width/height.
 * Ensures Android configures MediaCodec with actual Host desktop resolution (e.g. 2560x1440)
 * instead of hardcoding 1920x1080.
 */
private fun parseSpsDimensions(spsRaw: ByteArray?): Pair<Int, Int>? {
    if (spsRaw == null || spsRaw.size < 4) return null
    if ((spsRaw[0].toInt() and 0x1F) != 7) return null

    // Strip emulation prevention bytes (0x00 0x00 0x03 -> 0x00 0x00)
    val rbsp = ByteArray(spsRaw.size)
    var rbspLen = 0
    var zeros = 0
    for (i in 1 until spsRaw.size) {
        val b = spsRaw[i].toInt() and 0xFF
        if (zeros >= 2 && b == 3) {
            zeros = 0
            continue
        }
        zeros = if (b == 0) zeros + 1 else 0
        rbsp[rbspLen++] = b.toByte()
    }
    if (rbspLen < 3) return null

    var bitPos = 0
    fun readBit(): Int {
        if (bitPos >= rbspLen * 8) throw IndexOutOfBoundsException()
        val byteIdx = bitPos ushr 3
        val bitIdx = 7 - (bitPos and 7)
        bitPos += 1
        return (rbsp[byteIdx].toInt() ushr bitIdx) and 1
    }

    fun readBits(n: Int): Int {
        var v = 0
        repeat(n) { v = (v shl 1) or readBit() }
        return v
    }

    fun readUe(): Int {
        var leadingZeros = 0
        while (readBit() == 0) {
            leadingZeros += 1
            if (leadingZeros > 24) throw IllegalStateException()
        }
        if (leadingZeros == 0) return 0
        return ((1 shl leadingZeros) - 1) + readBits(leadingZeros)
    }

    fun readSe(): Int {
        val v = readUe()
        val sign = if ((v and 1) == 1) 1 else -1
        return sign * ((v + 1) ushr 1)
    }

    return runCatching {
        val profileIdc = readBits(8)
        readBits(8) // constraint_set flags + reserved
        readBits(8) // level_idc
        readUe()    // seq_parameter_set_id

        var chromaFormatIdc = 1
        if (profileIdc == 100 || profileIdc == 110 || profileIdc == 122 ||
            profileIdc == 244 || profileIdc == 44 || profileIdc == 83 ||
            profileIdc == 86 || profileIdc == 118 || profileIdc == 128 ||
            profileIdc == 138 || profileIdc == 139 || profileIdc == 134
        ) {
            chromaFormatIdc = readUe()
            if (chromaFormatIdc == 3) {
                readBit() // separate_colour_plane_flag
            }
            readUe() // bit_depth_luma_minus8
            readUe() // bit_depth_chroma_minus8
            readBit() // qpprime_y_zero_transform_bypass_flag
            val seqScalingMatrixPresent = readBit()
            if (seqScalingMatrixPresent == 1) {
                val count = if (chromaFormatIdc != 3) 8 else 12
                for (i in 0 until count) {
                    if (readBit() == 1) {
                        val sizeOfScalingList = if (i < 6) 16 else 64
                        var lastScale = 8
                        var nextScale = 8
                        for (j in 0 until sizeOfScalingList) {
                            if (nextScale != 0) {
                                val deltaScale = readSe()
                                nextScale = (lastScale + deltaScale + 256) % 256
                            }
                            lastScale = if (nextScale == 0) lastScale else nextScale
                        }
                    }
                }
            }
        }

        readUe() // log2_max_frame_num_minus4
        val picOrderCntType = readUe()
        if (picOrderCntType == 0) {
            readUe() // log2_max_pic_order_cnt_lsb_minus4
        } else if (picOrderCntType == 1) {
            readBit() // delta_pic_order_always_zero_flag
            readSe()  // offset_for_non_ref_pic
            readSe()  // offset_for_top_to_bottom_field
            val numRefFramesInPicOrderCntCycle = readUe()
            for (i in 0 until numRefFramesInPicOrderCntCycle) {
                readSe()
            }
        }
        readUe() // max_num_ref_frames
        readBit() // gaps_in_frame_num_value_allowed_flag

        val picWidthInMbsMinus1 = readUe()
        val picHeightInMapUnitsMinus1 = readUe()
        val frameMbsOnlyFlag = readBit()
        if (frameMbsOnlyFlag == 0) {
            readBit() // mb_adaptive_frame_field_flag
        }
        readBit() // direct_8x8_inference_flag

        var cropLeft = 0
        var cropRight = 0
        var cropTop = 0
        var cropBottom = 0
        if (readBit() == 1) {
            cropLeft = readUe()
            cropRight = readUe()
            cropTop = readUe()
            cropBottom = readUe()
        }

        val subWidthC = if (chromaFormatIdc == 1 || chromaFormatIdc == 2) 2 else 1
        val subHeightC = if (chromaFormatIdc == 1) 2 else 1
        val cropUnitX = subWidthC
        val cropUnitY = subHeightC * (2 - frameMbsOnlyFlag)

        val width = (picWidthInMbsMinus1 + 1) * 16 - (cropLeft + cropRight) * cropUnitX
        val height = (2 - frameMbsOnlyFlag) * (picHeightInMapUnitsMinus1 + 1) * 16 - (cropTop + cropBottom) * cropUnitY
        if (width >= 320 && height >= 240 && width <= 4096 && height <= 4096) {
            width to height
        } else {
            null
        }
    }.getOrNull()
}

private fun containsAnnexBIrapHevc(data: ByteArray): Boolean {
    var i = 0
    while (i + 3 < data.size) {
        if (data[i].toInt() == 0 && data[i + 1].toInt() == 0) {
            val hdr = when {
                data[i + 2].toInt() == 1 -> i + 3
                i + 4 < data.size && data[i + 2].toInt() == 0 && data[i + 3].toInt() == 1 -> i + 4
                else -> -1
            }
            if (hdr >= 0) {
                val nalType = (data[hdr].toInt() shr 1) and 0x3F
                if (nalType in 16..21) return true
            }
        }
        i += 1
    }
    return false
}

private const val CODEC_H264 = 1
private const val CODEC_HEVC = 2
private const val PROFILE_HW_LOW_LATENCY = 0
private const val PROFILE_HW_COMPAT = 1
private const val PROFILE_SW_COMPAT = 2
