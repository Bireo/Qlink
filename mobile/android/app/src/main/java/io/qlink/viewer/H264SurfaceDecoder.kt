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
class H264SurfaceDecoder(
    private val surface: Surface,
    private val releaseSurfaceOnStop: Boolean = false,
    private val onNeedIdr: (() -> Unit)? = null,
    private val onFirstFrameReady: ((H264SurfaceDecoder) -> Unit)? = null,
    private val onVideoAspectChanged: ((Float) -> Unit)? = null,
    private val onRequestCodecFallback: ((Int, Int, String) -> Unit)? = null,
    private val onOutput: ((Int, Long) -> Unit)? = null,
    private val onDecodeSubmit: ((Float, Float) -> Unit)? = null,
) {
    private data class QueuedFrame(
        val attempt: Long,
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

    @Volatile private var codec: MediaCodec? = null
    private val outputEpoch = AtomicLong()
    @Volatile private var codecOutputEpoch = -1L
    private val frameReadiness = SurfaceFrameReadiness()
    private val textureFrames = TextureFrameWindow()
    private val fallbackState = DecoderFallbackStateMachine()
    private var activeCodecType: Int
        get() = fallbackState.activeCodecType
        set(value) { fallbackState.activeCodecType = value }
    private var codecProfile: Int
        get() = fallbackState.codecProfile
        set(value) { fallbackState.codecProfile = value }
    private var firstIdrSubmittedMs: Long
        get() = fallbackState.firstIdrSubmittedMs
        set(value) { fallbackState.firstIdrSubmittedMs = value }
    private var hevcFallbackRequested: Boolean
        get() = fallbackState.hevcFallbackRequested
        set(value) { fallbackState.hevcFallbackRequested = value }
    private var lastHevcFallbackReqMs: Long
        get() = fallbackState.lastHevcFallbackReqMs
        set(value) { fallbackState.lastHevcFallbackReqMs = value }
    private var consecutiveSubmitFailures: Int = 0
    private var consecutiveInitFailures: Int = 0
    @Volatile
    private var receivedAnyFrame: Boolean = false
    @Volatile
    private var lastOutputSubmittedMs: Long = 0L
    @Volatile
    private var lastFrameSubmittedMs: Long = 0L
    @Volatile
    private var framesSubmittedSinceOutput: Int = 0
    @Volatile private var midSessionStallCount: Int = 0
    private var configuredHevcSps: ByteArray? = null

    @Volatile
    private var waitingKeyframe = true
    private var lastIdrReqMs = 0L
    private var cachedVps: ByteArray? = null
    private var cachedSps: ByteArray? = null
    private var cachedPps: ByteArray? = null
    private var configuredWidth: Int = 0
    private var configuredHeight: Int = 0
    private var hasOutputFormatAspect: Boolean = false
    @Volatile private var aspectReported = false
    @Volatile
    private var pendingCodecReset: Boolean = false

    private val queueLock = Object()
    private val inputOwner = DecoderInputFence()
    fun bindInputGeneration(generation: Long) = synchronized(queueLock) { inputOwner.bind(generation) }
    private val codecFlushLock = Object()
    // 3 帧低延迟微队列：遇关键帧清空旧帧保最新，队满非关键帧安全清空并请求 IDR，绝不喂入断链 P 帧
    private val pendingQueue = KeyframeQueue<QueuedFrame>(3, keepPendingIdr = true)
    private val running = AtomicBoolean(false)
    private val surfaceReleased = AtomicBoolean(false)
    private val retirement = RetirementLatch()
    // 工作线程世代号与退出释放开关：防止 start() 重启时旧工作线程 finally 误释放新会话共享 Surface
    private val workerGen = AtomicLong(0L)
    private val allowSurfaceReleaseOnExit = AtomicBoolean(true)
    @Volatile private var workerThread: Thread? = null
    @Volatile
    private var outputThread: Thread? = null
    @Volatile private var lastPtsUs = 0L
    private var stalePtsFloorUs = 0L
    private val submitTimeNsRing = LongArray(64)
    private val submitPtsUsRing = LongArray(64)
    private var submitRingPos = 0

    private fun releaseSurfaceIfOwned() {
        if (releaseSurfaceOnStop && surfaceReleased.compareAndSet(false, true)) {
            runCatching { surface.release() }
            retirement.finish()
        }
    }

    fun afterOwnedSurfaceRelease(action: () -> Unit) = retirement.after(action)

    @Volatile
    var videoAspect: Float = 16f / 9f
        private set

    fun start(width: Int = 1920, height: Int = 1080) {
        // NEVER release the brand-new Surface inside start()! Only stop prior threads if restarted.
        stopInternal(releaseSurface = false)
        if (workerThread?.isAlive == true || outputThread?.isAlive == true || !surface.isValid) return
        synchronized(queueLock) {
            codec = null
            fallbackState.reset()
            consecutiveSubmitFailures = 0
            consecutiveInitFailures = 0
            receivedAnyFrame = false
            lastPtsUs = 0L
            invalidateOutputLocked(resetFirstFrame = true)
            lastFrameSubmittedMs = 0L
            framesSubmittedSinceOutput = 0
            midSessionStallCount = 0
            configuredHevcSps = null
            waitingKeyframe = true
            cachedVps = null
            cachedSps = null
            cachedPps = null
            configuredWidth = width.coerceAtLeast(320)
            configuredHeight = height.coerceAtLeast(240)
            hasOutputFormatAspect = false
            aspectReported = false
            pendingCodecReset = false
            lastIdrReqMs = 0L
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
            try {
                outputLoop(mc)
            } catch (e: RuntimeException) {
                // The input worker owns codec release. Never stop a decoder
                // from its own output thread or race a surface replacement.
                val retry = synchronized(queueLock) {
                    if (!running.get() || codec !== mc || pendingCodecReset) return@synchronized false
                    invalidateOutputLocked()
                    if (activeCodecType == CODEC_HEVC && codecProfile >= PROFILE_HW_COMPAT) {
                        // The input thread emits the fallback request on its next tick.
                        hevcFallbackRequested = true
                        lastHevcFallbackReqMs = SystemClock.elapsedRealtime() - 1000L
                    } else if (codecProfile < PROFILE_SW_COMPAT) {
                        codecProfile++
                    }
                    pendingCodecReset = true
                    waitingKeyframe = true
                    pendingQueue.clear()
                    queueLock.notifyAll()
                    true
                }
                if (retry) {
                    Log.w("QlinkDecoder", "Restarting decoder output after ${e.javaClass.simpleName}")
                    triggerIdrThrottled()
                }
            }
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
            invalidateOutputLocked()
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

    private fun invalidateOutputLocked(resetFirstFrame: Boolean = false) {
        textureFrames.reset()
        frameReadiness.reset(outputEpoch.incrementAndGet(), resetFirstFrame)
        stalePtsFloorUs = lastPtsUs
        lastOutputSubmittedMs = 0L
        firstIdrSubmittedMs = 0L
    }

    private fun flushCodec(mc: MediaCodec) {
        val flushed = synchronized(codecFlushLock) {
            synchronized(queueLock) {
                if (codec !== mc || pendingCodecReset) return
                invalidateOutputLocked()
                runCatching { mc.flush() }.isSuccess.also { success ->
                    if (success) {
                        codecOutputEpoch = outputEpoch.get()
                    }
                }
            }
        }
        if (!flushed) teardownCodec()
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
                val format = MediaFormat.createVideoFormat(mime, w, h)
                val maxInput = maxOf(w * h, minInputBytes * 2, 4 * 1024 * 1024)
                format.setInteger(MediaFormat.KEY_MAX_INPUT_SIZE, maxInput)
                // Probe FEATURE_AdaptivePlayback and apply KEY_MAX_WIDTH/HEIGHT on BOTH
                // PROFILE_HW_LOW_LATENCY and PROFILE_HW_COMPAT when supported; use exact (w, h) otherwise.
                val adaptiveBounds = if (profile == PROFILE_SW_COMPAT) null else try {
                    CodecCapabilityProbe.adaptiveBounds(mc.codecInfo, mime, w, h, profile)
                } catch (_: RuntimeException) { null }
                adaptiveBounds?.let { bounds ->
                    format.setInteger(MediaFormat.KEY_MAX_WIDTH, bounds.maxWidth)
                    format.setInteger(MediaFormat.KEY_MAX_HEIGHT, bounds.maxHeight)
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
                mc.configure(format, surface, null, 0)
                mc.start()
                Log.i("QlinkDecoder", "Started decoder mime=$mime profile=$profile ${w}x${h} adaptive=${adaptiveBounds != null}")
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
        if (!running.get()) return
        val now = SystemClock.elapsedRealtime()
        if (force || now - lastIdrReqMs > 300L) {
            lastIdrReqMs = now
            onNeedIdr?.invoke()
        }
    }

    fun latchedOutputSize(): Pair<Int, Int>? = synchronized(queueLock) { textureFrames.latchedSize }

    fun latchedFps(): Float? = synchronized(queueLock) { textureFrames.fps(SystemClock.elapsedRealtime()) }

    fun hasReceivedFrames(): Boolean = receivedAnyFrame

    fun requireNextKeyframe() {
        synchronized(queueLock) { pendingQueue.requireKeyframe() }
        triggerIdrThrottled()
    }

    fun hasReadyFirstFrame(): Boolean = synchronized(queueLock) { frameReadiness.firstFrameReady }

    // TextureView can confirm that it acquired the current buffer when a driver omits
    // or delays the MediaCodec callback. It supplies the buffer timestamp in nanoseconds.
    fun onSurfaceTextureUpdated(timestampNs: Long) {
        if (timestampNs % 1000L != 0L) return
        val notify = synchronized(queueLock) {
            if (!running.get() || pendingCodecReset) return
            val ptsUs = timestampNs / 1000L
            textureFrames.latch(ptsUs, SystemClock.elapsedRealtime())
            frameReadiness.onTextureAcquired(outputEpoch.get(), ptsUs)
        }
        if (notify) onFirstFrameReady?.invoke(this)
    }

    /**
     * Non-blocking enqueue safe to call directly from JNI / Tokio threads.
     * Drops stale P-frames on backpressure and fast-forwards immediately to fresh IDR keyframes.
     */
    fun decodeFrame(generation: Long, annexB: ByteArray, keyframe: Boolean, rtpTs90k: Int, codecType: Int) {
        if (!running.get() || annexB.isEmpty()) return
        // Trust Rust's already-parsed keyframe flag to avoid full O(N) Annex-B byte scanning on every P-frame.
        val independent = keyframe
        var overflow = false
        val dropped = synchronized(queueLock) {
            val attempt = inputOwner.stamp(generation) ?: return
            if (!running.get()) return
            overflow = !independent && pendingQueue.size() >= 3
            val rejected = !pendingQueue.offer(QueuedFrame(attempt, annexB, independent, rtpTs90k, codecType), independent)
            if (!rejected) receivedAnyFrame = true
            queueLock.notifyAll()
            rejected
        }
        if (dropped) {
            if (overflow) onOutput?.invoke(4, 0L)
            triggerIdrThrottled()
        }
    }

    private fun decodeLoop() {
        while (running.get()) {
            // Check 1.2s startup + mid-session 0-FPS stall watchdog (5-level observable degradation chain):
            // HW_HEVC_LL -> HW_HEVC_STD -> CodecFallback(H264) -> HW_AVC_LL -> HW_AVC_STD -> SW_AVC
            val activeMc = synchronized(queueLock) { codec }
            val nowMs = SystemClock.elapsedRealtime()
            val startupAction = synchronized(queueLock) {
                val action = fallbackState.onTick(
                    nowMs, activeMc != null, frameReadiness.firstFrameReady && lastOutputSubmittedMs > 0L,
                )
                if (action != DecoderFallbackStateMachine.WatchdogAction.None) invalidateOutputLocked()
                action
            }
            when (val action = startupAction) {
                is DecoderFallbackStateMachine.WatchdogAction.RequestHevcFallback -> {
                    waitingKeyframe = true
                    if (activeMc != null) teardownCodec()
                    onRequestCodecFallback?.invoke(CODEC_HEVC, CODEC_H264, action.reason)
                    triggerIdrThrottled(force = true)
                }
                is DecoderFallbackStateMachine.WatchdogAction.AdvanceProfile -> {
                    waitingKeyframe = true
                    teardownCodec()
                    triggerIdrThrottled(force = true)
                }
                DecoderFallbackStateMachine.WatchdogAction.None -> {
                    if (activeMc != null && lastOutputSubmittedMs > 0L && framesSubmittedSinceOutput >= 6 && lastFrameSubmittedMs > 0L) {
                        // Detect a decoder stall from missing output while input is still arriving.
                        val sinceOutMs = nowMs - lastOutputSubmittedMs
                        val activeInputRecent = (nowMs - lastFrameSubmittedMs) < 1500L
                        if (activeInputRecent && sinceOutMs >= 1000L) {
                            framesSubmittedSinceOutput = 0
                            lastOutputSubmittedMs = nowMs
                            midSessionStallCount += 1
                            if (midSessionStallCount >= 2) {
                                midSessionStallCount = 0
                                if (activeCodecType == CODEC_HEVC && codecProfile >= PROFILE_HW_COMPAT) {
                                    if (fallbackState.onHevcConfigureFailed(nowMs)) {
                                        teardownCodec()
                                        waitingKeyframe = true
                                        onRequestCodecFallback?.invoke(CODEC_HEVC, CODEC_H264, "android_hevc_midsession_stall")
                                        triggerIdrThrottled(force = true)
                                    }
                                } else {
                                    if (codecProfile < PROFILE_SW_COMPAT) codecProfile += 1
                                    teardownCodec()
                                    waitingKeyframe = true
                                    triggerIdrThrottled(force = true)
                                }
                            } else {
                                flushCodec(activeMc)
                                waitingKeyframe = true
                                triggerIdrThrottled(force = true)
                            }
                        }
                    }
                }
            }

            if (pendingCodecReset) {
                pendingCodecReset = false
                teardownCodec()
            }
            val item: QueuedFrame? = synchronized(queueLock) {
                if (running.get() && pendingQueue.isEmpty() && !pendingCodecReset) {
                    try {
                        queueLock.wait(25)
                    } catch (_: InterruptedException) {
                        return
                    }
                }
                if (pendingCodecReset || !running.get()) null else pendingQueue.pollFirst()
            }
            if (pendingCodecReset) {
                pendingCodecReset = false
                teardownCodec()
                continue
            }
            if (item == null) continue
            try {
                processFrame(item)
            } catch (e: RuntimeException) {
                if (!running.get()) return
                Log.w("QlinkDecoder", "Restarting decoder input after ${e.javaClass.simpleName}")
                teardownCodec()
                waitingKeyframe = true
                triggerIdrThrottled()
            }
        }
    }

    private fun outputLoop(mc: MediaCodec) {
        // Output thread owns this codec only. Never infer dimensions from requests or SPS fallbacks.
        var declaredOutputSize: Pair<Int, Int>? = null
        val info = MediaCodec.BufferInfo()
        while (running.get() && !Thread.currentThread().isInterrupted) {
            val activeNow = synchronized(queueLock) { codec === mc }
            if (!activeNow) break

            val epoch = outputEpoch.get()
            val firstIdx = synchronized(codecFlushLock) {
                if (!running.get() || Thread.currentThread().isInterrupted) return
                if (codecOutputEpoch != epoch || outputEpoch.get() != epoch) return@synchronized -1
                mc.dequeueOutputBuffer(info, 2_000L)
            }
            if (firstIdx == MediaCodec.INFO_TRY_AGAIN_LATER) {
                continue
            }
            if (firstIdx >= 0) {
                // Drain any additional ready outputs and render ONLY the newest decoded frame immediately!
                if (info.flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG != 0) {
                    synchronized(codecFlushLock) {
                        if (outputEpoch.get() == epoch) runCatching { mc.releaseOutputBuffer(firstIdx, false) }
                    }
                    continue
                }
                var newestIdx = firstIdx
                var outPts = info.presentationTimeUs
                var outSize = declaredOutputSize
                // Bound catch-up even while a high-refresh producer keeps
                // supplying frames. The first picture should reach the UI now.
                var remaining = if (hasReadyFirstFrame()) 6 else 0
                while (remaining-- > 0 && running.get() && !Thread.currentThread().isInterrupted) {
                    val nextIdx = synchronized(codecFlushLock) {
                        if (!running.get() || outputEpoch.get() != epoch) -1
                        else mc.dequeueOutputBuffer(info, 0)
                    }
                    if (nextIdx >= 0) {
                        if (info.flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG != 0) {
                            synchronized(codecFlushLock) {
                                if (outputEpoch.get() == epoch) runCatching { mc.releaseOutputBuffer(nextIdx, false) }
                            }
                            continue
                        }
                        synchronized(codecFlushLock) {
                            if (outputEpoch.get() == epoch) runCatching { mc.releaseOutputBuffer(newestIdx, false) }
                        }
                        onOutput?.invoke(2, 0L)
                        newestIdx = nextIdx
                        outPts = info.presentationTimeUs
                        outSize = declaredOutputSize
                    } else if (nextIdx == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED) {
                        declaredOutputSize = handleOutputFormatChanged(mc)
                    } else {
                        break
                    }
                }
                val decodedNowNs = System.nanoTime()
                var matchedSubmitNs = 0L
                synchronized(queueLock) {
                    for (i in submitPtsUsRing.indices) {
                        if (submitPtsUsRing[i] == outPts) {
                            matchedSubmitNs = submitTimeNsRing[i]
                            break
                        }
                    }
                }
                var submitStartNs = 0L
                var invalidatedOrNonPicture = false
                val submitted = synchronized(codecFlushLock) {
                    synchronized(queueLock) {
                        if (!running.get() || codec !== mc || outputEpoch.get() != epoch) {
                            invalidatedOrNonPicture = true
                            false
                        } else if (outPts <= stalePtsFloorUs) {
                            invalidatedOrNonPicture = true
                            runCatching { mc.releaseOutputBuffer(newestIdx, false) }
                            false
                        } else {
                            submitStartNs = System.nanoTime()
                            mc.releaseOutputBuffer(newestIdx, true)
                            frameReadiness.onSubmitted(epoch, outPts)
                            textureFrames.submit(outPts, outSize)
                            lastOutputSubmittedMs = SystemClock.elapsedRealtime()
                            framesSubmittedSinceOutput = 0
                            midSessionStallCount = 0
                            true
                        }
                    }
                }
                if (!submitted) {
                    if (!invalidatedOrNonPicture && running.get() && codec === mc && outputEpoch.get() == epoch) {
                        onOutput?.invoke(4, 0L)
                        triggerIdrThrottled()
                    }
                    continue
                }
                if (codec !== mc || outputEpoch.get() != epoch) continue
                val afterSubmitNs = System.nanoTime()
                if (matchedSubmitNs > 0L && decodedNowNs >= matchedSubmitNs) {
                    val decMs = ((decodedNowNs - matchedSubmitNs) / 1_000_000.0).toFloat().coerceIn(0.1f, 200f)
                    val submitMs = ((afterSubmitNs - submitStartNs) / 1_000_000.0).toFloat().coerceIn(0.1f, 100f)
                    onDecodeSubmit?.invoke(decMs, submitMs)
                } else {
                    onOutput?.invoke(3, 0L)
                    onDecodeSubmit?.invoke(0f, ((afterSubmitNs - submitStartNs) / 1_000_000f).coerceAtLeast(0.1f))
                }
            } else if (firstIdx == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED) {
                declaredOutputSize = handleOutputFormatChanged(mc)
            }
        }
    }

    private fun handleOutputFormatChanged(mc: MediaCodec): Pair<Int, Int>? = runCatching {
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
                w to h
            } else null
        }.getOrNull()

    private fun updateAspectIfChanged(w: Int, h: Int) {
        if (w <= 0 || h <= 0) return
        val nextAspect = w.toFloat() / h.toFloat()
        if (!aspectReported || kotlin.math.abs(videoAspect - nextAspect) > 0.005f) {
            aspectReported = true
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

    private fun ensureCodecStarted(codecType: Int, scan: AnnexBScan, payloadBytes: Int, attempt: Long): MediaCodec? {
        synchronized(queueLock) {
            if (!inputOwner.valid(attempt)) return null
            codec?.let { return it }
        }
        val isHevc = (codecType == CODEC_HEVC)
        val sps = scan.sps
        val pps = scan.pps
        if (!scan.hasIdr || sps == null || pps == null || (isHevc && scan.vps == null)) {
            return null
        }
        val parsedDims = if (isHevc) parseHevcSpsDimensions(sps) else parseSpsDimensions(sps)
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
            if (isHevc) {
                val nowMs = SystemClock.elapsedRealtime()
                if (fallbackState.onHevcConfigureFailed(nowMs)) {
                    onRequestCodecFallback?.invoke(CODEC_HEVC, CODEC_H264, "android_hevc_init_failed")
                    triggerIdrThrottled(force = true)
                }
            }
            return null
        }

        val (mc, usedProfile) = created
        val accepted = synchronized(queueLock) bind@{
            if (!running.get() || !inputOwner.valid(attempt)) return@bind false
            codec = mc
            codecOutputEpoch = outputEpoch.get()
            activeCodecType = codecType
            codecProfile = usedProfile
            firstIdrSubmittedMs = 0L
            configuredHevcSps = if (isHevc) sps.copyOf() else null
            true
        }
        if (!accepted) {
            runCatching { mc.stop() }
            runCatching { mc.release() }
            return null
        }
        // Optional Surface feedback. Late callbacks from a released codec are ignored.
        runCatching {
            mc.setOnFrameRenderedListener({ source, ptsUs, renderNs ->
                val notify = synchronized(queueLock) {
                    if (!running.get() || codec !== source || pendingCodecReset) {
                        return@setOnFrameRenderedListener
                    }
                    frameReadiness.onRendered(outputEpoch.get(), ptsUs)
                        ?: return@setOnFrameRenderedListener
                }
                val age = System.nanoTime() - renderNs
                if (age in 0L until 1_000_000_000L) onOutput?.invoke(1, age)
                if (notify) onFirstFrameReady?.invoke(this)
            }, android.os.Handler(android.os.Looper.getMainLooper()))
        }
        spawnOutputThread(mc)
        return mc
    }

    private fun submitPayloadToCodec(mc: MediaCodec, payload: ByteArray, isIdr: Boolean, isHevc: Boolean): Boolean {
        if (payload.isEmpty() || !running.get()) return payload.isEmpty()
        val framePts = nextMonotonicPtsUs()
        return submitPayloadWithSink(
            payload = payload,
            isIdr = isIdr,
            isHevc = isHevc,
            ptsUs = framePts,
            isRunning = { running.get() },
            dequeueBuffer = {
                val idx = mc.dequeueInputBuffer(12_000)
                if (idx < 0) -1 to null else idx to mc.getInputBuffer(idx)
            },
            queueBuffer = { idx, len, pts, flags ->
                mc.queueInputBuffer(idx, 0, len, pts, flags)
            },
            onDequeuedFirst = {
                synchronized(queueLock) {
                    val slot = submitRingPos and 63
                    submitPtsUsRing[slot] = framePts
                    submitTimeNsRing[slot] = System.nanoTime()
                    submitRingPos++
                }
            },
        )
    }

    private fun processFrame(item: QueuedFrame) {
        if (!synchronized(queueLock) { inputOwner.valid(item.attempt) && running.get() }) return
        val isHevc = (item.codecType == CODEC_HEVC)
        val switching = item.codecType != activeCodecType
        // A codec change invalidates the other bitstream's parameter sets
        // before parsing this IDR. Keep the new sets for the next recovery.
        if (switching && !item.keyframe) {
            triggerIdrThrottled()
            return
        }
        if (switching) {
            cachedVps = null
            cachedSps = null
            cachedPps = null
        }
        val active = codec
        if (!switching && active != null && !item.keyframe && !waitingKeyframe &&
            !hevcFallbackRequested && beginsWithDeltaSlice(item.annexB, isHevc)
        ) {
            submitFrame(active, item.annexB, false, isHevc, item.attempt)
            return
        }
        val scan = scanAnnexB(item.annexB, isHevc)
        val nowMs = SystemClock.elapsedRealtime()
        when (fallbackState.onIncomingFrame(item.codecType, scan.hasIdr, nowMs)) {
            DecoderFallbackStateMachine.IncomingAction.DropAndRetryFallback -> {
                onRequestCodecFallback?.invoke(CODEC_HEVC, CODEC_H264, "android_hevc_fallback_retry")
                triggerIdrThrottled(force = true)
                return
            }
            DecoderFallbackStateMachine.IncomingAction.Drop -> return
            DecoderFallbackStateMachine.IncomingAction.Process -> Unit
        }
        // Clean mid-session codec switch (e.g. HEVC -> H.264 fallback, even after teardownCodec() set codec = null).
        if (switching) {
            if (codec != null) teardownCodec()
            activeCodecType = item.codecType
            configuredHevcSps = null
            codecProfile = PROFILE_HW_LOW_LATENCY
            waitingKeyframe = true
            firstIdrSubmittedMs = 0L
            consecutiveInitFailures = 0
            consecutiveSubmitFailures = 0
        }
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
                    parseHevcSpsDimensions(scan.sps)?.let { (w, h) ->
                        configuredWidth = w
                        configuredHeight = h
                    }
                    configuredHevcSps = null
                    teardownCodec()
                }
            }
        }

        val payload = if (scan.hasIdr) prependParamSets(item.annexB, scan, isHevc) else item.annexB
        val mc = ensureCodecStarted(item.codecType, scan, payload.size, item.attempt)
        if (!synchronized(queueLock) { inputOwner.valid(item.attempt) && running.get() }) return
        if (mc == null) {
            if (scan.hasIdr) {
                consecutiveInitFailures += 1
                if (consecutiveInitFailures >= 2) {
                    consecutiveInitFailures = 0
                    if (isHevc) {
                        if (fallbackState.onHevcConfigureFailed(SystemClock.elapsedRealtime())) {
                            onRequestCodecFallback?.invoke(CODEC_HEVC, CODEC_H264, "android_hevc_init_retry_failed")
                        }
                    } else if (codecProfile < PROFILE_SW_COMPAT) {
                        codecProfile += 1
                    }
                }
            }
            waitingKeyframe = true
            triggerIdrThrottled(force = isHevc && hevcFallbackRequested)
            return
        }
        consecutiveInitFailures = 0
        submitFrame(mc, payload, scan.hasIdr, isHevc, item.attempt)
    }

    private fun beginsWithDeltaSlice(bytes: ByteArray, hevc: Boolean): Boolean {
        if (bytes.size < 5 || bytes[0].toInt() != 0 || bytes[1].toInt() != 0) return false
        val header = when {
            bytes[2].toInt() == 1 -> 3
            bytes[2].toInt() == 0 && bytes[3].toInt() == 1 -> 4
            else -> return false
        }
        val value = bytes[header].toInt() and 0xff
        return if (hevc) ((value shr 1) and 0x3f) in 0..9 else (value and 0x1f) == 1
    }

    private fun submitFrame(mc: MediaCodec, payload: ByteArray, idr: Boolean, hevc: Boolean, attempt: Long) {
        val epoch = synchronized(queueLock) {
            if (!running.get() || pendingCodecReset || !inputOwner.valid(attempt) || codec !== mc) return
            outputEpoch.get()
        }
        val result = try {
            submitPayloadToCodec(mc, payload, idr, hevc)
        } catch (_: RuntimeException) {
            false
        }
        synchronized(queueLock) {
            if (!inputOwner.valid(attempt) || !running.get() || outputEpoch.get() != epoch || codec !== mc) return
            if (result) {
                consecutiveSubmitFailures = 0
                val now = SystemClock.elapsedRealtime()
                lastFrameSubmittedMs = now
                framesSubmittedSinceOutput++
                if (idr && firstIdrSubmittedMs == 0L) firstIdrSubmittedMs = now
                return
            }
        }
        consecutiveSubmitFailures++
        if (consecutiveSubmitFailures < 3) {
            flushCodec(mc)
        } else {
            consecutiveSubmitFailures = 0
            teardownCodec()
            if (hevc && codecProfile >= PROFILE_HW_COMPAT) {
                if (fallbackState.onHevcConfigureFailed(SystemClock.elapsedRealtime())) {
                    onRequestCodecFallback?.invoke(CODEC_HEVC, CODEC_H264, "android_hevc_submit_failed")
                }
            } else if (codecProfile < PROFILE_SW_COMPAT) {
                codecProfile++
            }
        }
        waitingKeyframe = true
        triggerIdrThrottled()
    }

    /**
     * Resets first-frame & keyframe gates when a new/reconnected session reuses the same live TextureView.
     * Clears cached parameter sets and tears down the active MediaCodec so it cleanly re-initializes
     * on the first IDR with fresh SPS/PPS/VPS after a 5G handover or resolution change.
     */
    fun resetForNewSession(generation: Long) {
        val shouldTeardownInline = synchronized(queueLock) {
            inputOwner.bind(generation)
            invalidateOutputLocked(resetFirstFrame = true)
            pendingQueue.clear()
            waitingKeyframe = true
            fallbackState.reset()
            framesSubmittedSinceOutput = 0
            midSessionStallCount = 0
            consecutiveSubmitFailures = 0
            consecutiveInitFailures = 0
            receivedAnyFrame = false
            hasOutputFormatAspect = false
            lastIdrReqMs = 0L
            cachedVps = null
            cachedSps = null
            cachedPps = null
            configuredHevcSps = null
            pendingCodecReset = true
            queueLock.notifyAll()
            !running.get() || workerThread?.isAlive != true
        }
        if (shouldTeardownInline) {
            pendingCodecReset = false
            teardownCodec()
        }
        // The new connection/surface requests an IDR once actually bound. Never send
        // one to the old or already-closed transport from a lifecycle reset.
    }

    /** One-shot retirement of a detached TextureView. The input worker's finally
     * owns codec/output-thread/Surface teardown; Android's UI thread never joins it. */
    fun retire() {
        allowSurfaceReleaseOnExit.set(true)
        running.set(false)
        synchronized(queueLock) {
            pendingQueue.clear()
            queueLock.notifyAll()
        }
        val input = workerThread
        if (input?.isAlive == true) {
            input.interrupt()
        } else {
            releaseSurfaceIfOwned()
        }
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

internal data class AdaptiveBounds(
    val maxWidth: Int,
    val maxHeight: Int,
)

internal fun computeAdaptiveFormatBounds(
    width: Int,
    height: Int,
    profile: Int,
    adaptiveSupported: Boolean,
    capMaxWidth: Int = 0,
    capMaxHeight: Int = 0,
    supportsPair: (Int, Int) -> Boolean = { _, _ -> false },
): AdaptiveBounds? {
    if (!adaptiveSupported || (profile != PROFILE_HW_LOW_LATENCY && profile != PROFILE_HW_COMPAT)) return null
    if (width <= 0 || height <= 0 || capMaxWidth < width || capMaxHeight < height) return null
    val portrait = height > width
    fun oriented(long: Int, short: Int) = if (portrait) AdaptiveBounds(short, long) else AdaptiveBounds(long, short)
    val target = oriented(3840, 2160)
    val limit = AdaptiveBounds(minOf(capMaxWidth, maxOf(width, target.maxWidth)),
        minOf(capMaxHeight, maxOf(height, target.maxHeight)))
    // Allocate only a pair that this exact decoder advertises. If the larger
    // pair is invalid, keep adaptive playback at a verified smaller size;
    // if the metadata is absent, omit the optional hints and configure normally.
    return listOf(limit, oriented(2560, 1440), oriented(1920, 1080), oriented(1280, 720),
        AdaptiveBounds(width, height)).distinct().firstOrNull { (w, h) ->
        w in width..limit.maxWidth && h in height..limit.maxHeight &&
            try { supportsPair(w, h) } catch (_: RuntimeException) { false }
    }
}

internal data class CodecChunk(
    val bytes: ByteArray,
    val flags: Int,
)

internal fun planAnnexBSubmissions(
    payload: ByteArray,
    maxChunkBytes: Int,
    isIdr: Boolean,
    isHevc: Boolean,
): List<CodecChunk> {
    if (payload.isEmpty() || maxChunkBytes <= 0) return emptyList()
    if (payload.size <= maxChunkBytes) {
        return listOf(CodecChunk(payload, if (isIdr) MediaCodec.BUFFER_FLAG_KEY_FRAME else 0))
    }

    val nalRanges = ArrayList<Pair<Int, Int>>(8)
    var i = 0
    val starts = ArrayList<Pair<Int, Int>>(8)
    while (i + 3 <= payload.size) {
        if (payload[i].toInt() == 0 && payload[i + 1].toInt() == 0) {
            if (i + 4 <= payload.size && payload[i + 2].toInt() == 0 && payload[i + 3].toInt() == 1) {
                starts.add(i to (i + 4))
                i += 4
                continue
            } else if (payload[i + 2].toInt() == 1) {
                starts.add(i to (i + 3))
                i += 3
                continue
            }
        }
        i += 1
    }
    for (idx in starts.indices) {
        val s = starts[idx].second
        val e = if (idx + 1 < starts.size) starts[idx + 1].first else payload.size
        if (s < e) nalRanges.add(s to e)
    }

    val frameFlag = if (isIdr) MediaCodec.BUFFER_FLAG_KEY_FRAME else 0
    if (nalRanges.isEmpty()) {
        val out = ArrayList<CodecChunk>((payload.size + maxChunkBytes - 1) / maxChunkBytes)
        var pos = 0
        while (pos < payload.size) {
            val end = minOf(payload.size, pos + maxChunkBytes)
            val f = if (end < payload.size) frameFlag or MediaCodec.BUFFER_FLAG_PARTIAL_FRAME else frameFlag
            out.add(CodecChunk(payload.copyOfRange(pos, end), f))
            pos = end
        }
        return out
    }

    val configNals = ArrayList<ByteArray>(4)
    val pictureNals = ArrayList<ByteArray>(8)
    var totalConfigLen = 0
    var totalPictureLen = 0
    for ((s, e) in nalRanges) {
        val isConfig = if (isHevc) {
            val t = (payload[s].toInt() shr 1) and 0x3F
            t == 32 || t == 33 || t == 34
        } else {
            val t = payload[s].toInt() and 0x1F
            t == 7 || t == 8
        }
        val nalWithSc = ByteArray(4 + (e - s))
        nalWithSc[0] = 0; nalWithSc[1] = 0; nalWithSc[2] = 0; nalWithSc[3] = 1
        System.arraycopy(payload, s, nalWithSc, 4, e - s)
        if (isConfig) {
            configNals.add(nalWithSc)
            totalConfigLen += nalWithSc.size
        } else {
            pictureNals.add(nalWithSc)
            totalPictureLen += nalWithSc.size
        }
    }

    val out = ArrayList<CodecChunk>(4)
    if (totalConfigLen > 0) {
        val mergedConfig = ByteArray(totalConfigLen)
        var pos = 0
        for (c in configNals) {
            System.arraycopy(c, 0, mergedConfig, pos, c.size)
            pos += c.size
        }
        var off = 0
        while (off < mergedConfig.size) {
            val end = minOf(mergedConfig.size, off + maxChunkBytes)
            out.add(CodecChunk(mergedConfig.copyOfRange(off, end), MediaCodec.BUFFER_FLAG_CODEC_CONFIG))
            off = end
        }
    }

    if (totalPictureLen == 0) {
        return out
    }
    if (totalPictureLen <= maxChunkBytes) {
        val mergedPic = ByteArray(totalPictureLen)
        var pos = 0
        for (p in pictureNals) {
            System.arraycopy(p, 0, mergedPic, pos, p.size)
            pos += p.size
        }
        out.add(CodecChunk(mergedPic, frameFlag))
        return out
    }

    // Greedily pack picture NALs into `maxChunkBytes` chunks to minimize PARTIAL_FRAME splits.
    val rawPicChunks = ArrayList<ByteArray>(4)
    var curLen = 0
    val curGroup = ArrayList<ByteArray>(4)
    fun flushGroup() {
        if (curGroup.isEmpty()) return
        val buf = ByteArray(curLen)
        var pos = 0
        for (g in curGroup) {
            System.arraycopy(g, 0, buf, pos, g.size)
            pos += g.size
        }
        rawPicChunks.add(buf)
        curGroup.clear()
        curLen = 0
    }
    for (p in pictureNals) {
        if (p.size > maxChunkBytes) {
            flushGroup()
            var off = 0
            while (off < p.size) {
                val end = minOf(p.size, off + maxChunkBytes)
                rawPicChunks.add(p.copyOfRange(off, end))
                off = end
            }
        } else {
            if (curLen + p.size > maxChunkBytes) {
                flushGroup()
            }
            curGroup.add(p)
            curLen += p.size
        }
    }
    flushGroup()

    for (idx in rawPicChunks.indices) {
        val isLast = (idx == rawPicChunks.lastIndex)
        val flags = if (isLast) frameFlag else (frameFlag or MediaCodec.BUFFER_FLAG_PARTIAL_FRAME)
        out.add(CodecChunk(rawPicChunks[idx], flags))
    }
    return out
}

internal fun queueBufferChunksWithSink(
    bytes: ByteArray,
    offset: Int,
    len: Int,
    ptsUs: Long,
    flags: Int,
    preIdx: Int = -1,
    preBuf: ByteBuffer? = null,
    moreSlicesInFrame: Boolean = false,
    isConfigChunk: Boolean = false,
    isRunning: () -> Boolean,
    dequeueBuffer: () -> Pair<Int, ByteBuffer?>,
    queueBuffer: (index: Int, len: Int, ptsUs: Long, flags: Int) -> Unit,
): Boolean {
    var pos = offset
    val end = offset + len
    var nextIdx = preIdx
    var nextBuf = preBuf
    while (pos < end && isRunning()) {
        val inIdx: Int
        val buf: ByteBuffer
        if (nextIdx >= 0 && nextBuf != null) {
            inIdx = nextIdx
            buf = nextBuf
            nextIdx = -1
            nextBuf = null
        } else {
            val (dqIdx, dqBuf) = dequeueBuffer()
            if (dqIdx < 0 || dqBuf == null) return false
            dqBuf.clear()
            inIdx = dqIdx
            buf = dqBuf
        }
        val cap = buf.capacity()
        if (cap <= 0) return false
        val remaining = end - pos
        val chunk = minOf(remaining, cap)
        buf.put(bytes, pos, chunk)
        pos += chunk
        val isPartial = !isConfigChunk && ((pos < end) || moreSlicesInFrame)
        val chunkFlags = if (isPartial) {
            flags or MediaCodec.BUFFER_FLAG_PARTIAL_FRAME
        } else {
            flags
        }
        queueBuffer(inIdx, chunk, ptsUs, chunkFlags)
    }
    return pos >= end
}

internal fun submitPayloadWithSink(
    payload: ByteArray,
    isIdr: Boolean,
    isHevc: Boolean,
    ptsUs: Long,
    isRunning: () -> Boolean,
    dequeueBuffer: () -> Pair<Int, ByteBuffer?>,
    queueBuffer: (index: Int, len: Int, ptsUs: Long, flags: Int) -> Unit,
    onDequeuedFirst: (() -> Unit)? = null,
): Boolean {
    if (payload.isEmpty()) return true
    if (!isRunning()) return false
    val (firstIdx, firstBuf) = dequeueBuffer()
    if (firstIdx < 0 || firstBuf == null) return false
    firstBuf.clear()
    val cap = firstBuf.capacity()
    if (cap <= 0) return false

    if (payload.size <= cap) {
        onDequeuedFirst?.invoke()
        firstBuf.put(payload)
        queueBuffer(firstIdx, payload.size, ptsUs, if (isIdr) MediaCodec.BUFFER_FLAG_KEY_FRAME else 0)
        return true
    }
    val chunks = planAnnexBSubmissions(payload, cap, isIdr, isHevc)
    if (chunks.isEmpty()) {
        queueBuffer(firstIdx, 0, ptsUs, 0)
        return true
    }
    onDequeuedFirst?.invoke()

    val lastPictureIdx = chunks.indexOfLast {
        (it.flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG) == 0
    }
    for (idx in chunks.indices) {
        val chunk = chunks[idx]
        val targetIdx: Int
        val targetBuf: ByteBuffer
        if (idx == 0) {
            targetIdx = firstIdx
            targetBuf = firstBuf
        } else {
            val (nextIdx, nextBuf) = dequeueBuffer()
            if (nextIdx < 0 || nextBuf == null) return false
            nextBuf.clear()
            targetIdx = nextIdx
            targetBuf = nextBuf
        }
        val isConfigChunk = (chunk.flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG) != 0
        val moreSlicesInFrame = !isConfigChunk && lastPictureIdx >= 0 && idx < lastPictureIdx
        if (chunk.bytes.size > targetBuf.capacity()) {
            val ok = queueBufferChunksWithSink(
                bytes = chunk.bytes,
                offset = 0,
                len = chunk.bytes.size,
                ptsUs = ptsUs,
                flags = chunk.flags,
                preIdx = targetIdx,
                preBuf = targetBuf,
                moreSlicesInFrame = moreSlicesInFrame,
                isConfigChunk = isConfigChunk,
                isRunning = isRunning,
                dequeueBuffer = dequeueBuffer,
                queueBuffer = queueBuffer,
            )
            if (!ok) return false
        } else {
            targetBuf.put(chunk.bytes)
            queueBuffer(targetIdx, chunk.bytes.size, ptsUs, chunk.flags)
        }
    }
    return true
}

// Called under queueLock. PTS values are unique across flushes of the same codec.
internal class SurfaceFrameReadiness {
    private val pendingRenderCallbacks = LinkedHashSet<Long>()
    private var epoch = 0L
    var firstFrameReady = false
        private set

    fun reset(epoch: Long, resetFirstFrame: Boolean) {
        this.epoch = epoch
        pendingRenderCallbacks.clear()
        if (resetFirstFrame) firstFrameReady = false
    }

    fun onSubmitted(epoch: Long, ptsUs: Long) {
        if (epoch != this.epoch) return
        if (pendingRenderCallbacks.size >= 160) {
            pendingRenderCallbacks.remove(pendingRenderCallbacks.first())
        }
        pendingRenderCallbacks.add(ptsUs)
    }

    /** Null indicates that this callback does not belong to a current submission. */
    fun onRendered(epoch: Long, ptsUs: Long): Boolean? {
        if (epoch != this.epoch || !pendingRenderCallbacks.remove(ptsUs)) return null
        return markReady()
    }

    fun onTextureAcquired(epoch: Long, ptsUs: Long): Boolean {
        return epoch == this.epoch && ptsUs in pendingRenderCallbacks && markReady()
    }

    private fun markReady(): Boolean {
        if (firstFrameReady) return false
        firstFrameReady = true
        return true
    }
}

internal class DecoderFallbackStateMachine {
    sealed interface WatchdogAction {
        data object None : WatchdogAction
        data class AdvanceProfile(val nextProfile: Int) : WatchdogAction
        data class RequestHevcFallback(val reason: String) : WatchdogAction
    }

    enum class IncomingAction {
        Process,
        Drop,
        DropAndRetryFallback,
    }

    @Volatile var activeCodecType: Int = CODEC_H264
    @Volatile var codecProfile: Int = PROFILE_HW_LOW_LATENCY
    @Volatile var firstIdrSubmittedMs: Long = 0L
    @Volatile var hevcFallbackRequested: Boolean = false
    @Volatile var lastHevcFallbackReqMs: Long = 0L

    fun reset() {
        activeCodecType = CODEC_H264
        codecProfile = PROFILE_HW_LOW_LATENCY
        firstIdrSubmittedMs = 0L
        hevcFallbackRequested = false
        lastHevcFallbackReqMs = 0L
    }

    fun onTick(nowMs: Long, hasActiveCodec: Boolean, hasSubmittedOutput: Boolean): WatchdogAction {
        if (hasSubmittedOutput) return WatchdogAction.None
        if (hevcFallbackRequested) {
            if (nowMs - lastHevcFallbackReqMs >= 1000L) {
                lastHevcFallbackReqMs = nowMs
                firstIdrSubmittedMs = 0L
                return WatchdogAction.RequestHevcFallback("android_hevc_fallback_retry")
            }
            return WatchdogAction.None
        }
        if (hasActiveCodec && firstIdrSubmittedMs > 0L && (nowMs - firstIdrSubmittedMs) >= 900L) {
            if (activeCodecType == CODEC_HEVC) {
                if (codecProfile < PROFILE_HW_COMPAT) {
                    codecProfile = PROFILE_HW_COMPAT
                    firstIdrSubmittedMs = 0L
                    return WatchdogAction.AdvanceProfile(codecProfile)
                }
                hevcFallbackRequested = true
                lastHevcFallbackReqMs = nowMs
                firstIdrSubmittedMs = 0L
                return WatchdogAction.RequestHevcFallback("android_hevc_watchdog_900ms")
            } else if (codecProfile < PROFILE_SW_COMPAT) {
                codecProfile += 1
                firstIdrSubmittedMs = 0L
                return WatchdogAction.AdvanceProfile(codecProfile)
            }
        }
        return WatchdogAction.None
    }

    fun onHevcConfigureFailed(nowMs: Long): Boolean {
        val shouldEmit = !hevcFallbackRequested || (nowMs - lastHevcFallbackReqMs >= 1000L)
        hevcFallbackRequested = true
        if (shouldEmit) {
            lastHevcFallbackReqMs = nowMs
        }
        firstIdrSubmittedMs = 0L
        return shouldEmit
    }

    fun onIncomingFrame(codecType: Int, hasIdr: Boolean, nowMs: Long): IncomingAction {
        val isHevc = (codecType == CODEC_HEVC)
        if (isHevc && hevcFallbackRequested) {
            if (nowMs - lastHevcFallbackReqMs >= 1000L) {
                lastHevcFallbackReqMs = nowMs
                return IncomingAction.DropAndRetryFallback
            }
            return IncomingAction.Drop
        }
        if (!isHevc && hevcFallbackRequested && hasIdr) {
            hevcFallbackRequested = false
            lastHevcFallbackReqMs = 0L
        }
        return IncomingAction.Process
    }

}

/**
 * Minimal H.264 Annex-B RBSP Exp-Golomb parser for SPS (NAL 7) width/height.
 * Ensures Android configures MediaCodec with actual Host desktop resolution (e.g. 2560x1440)
 * instead of hardcoding 1920x1080.
 */
internal fun parseSpsDimensions(spsRaw: ByteArray?): Pair<Int, Int>? {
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

/**
 * ITU-T H.265 / HEVC Annex-B RBSP Exp-Golomb parser for SPS (NAL 33) width/height.
 * Ensures 2K/2.5K/4K HEVC streams configure MediaCodec with exact desktop dimensions.
 */
internal fun parseHevcSpsDimensions(spsRaw: ByteArray?): Pair<Int, Int>? {
    if (spsRaw == null || spsRaw.size < 8) return null
    val forbidden = (spsRaw[0].toInt() ushr 7) and 1
    val nalType = (spsRaw[0].toInt() ushr 1) and 0x3F
    if (forbidden != 0 || nalType != 33) return null

    // Strip 2-byte HEVC NAL header and emulation prevention bytes (0x00 0x00 0x03 -> 0x00 0x00)
    val rbsp = ByteArray(spsRaw.size)
    var rbspLen = 0
    var zeros = 0
    for (i in 2 until spsRaw.size) {
        val b = spsRaw[i].toInt() and 0xFF
        if (zeros >= 2 && b == 3) {
            zeros = 0
            continue
        }
        zeros = if (b == 0) zeros + 1 else 0
        rbsp[rbspLen++] = b.toByte()
    }
    if (rbspLen < 12) return null

    var bitPos = 0
    fun readBit(): Int {
        if (bitPos >= rbspLen * 8) throw IndexOutOfBoundsException()
        val byteIdx = bitPos ushr 3
        val bitIdx = 7 - (bitPos and 7)
        bitPos += 1
        return (rbsp[byteIdx].toInt() ushr bitIdx) and 1
    }

    fun skipBits(n: Int) {
        if (n < 0 || bitPos + n > rbspLen * 8) throw IndexOutOfBoundsException()
        bitPos += n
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

    return runCatching {
        readBits(4) // sps_video_parameter_set_id
        val maxSubLayersMinus1 = readBits(3)
        if (maxSubLayersMinus1 > 6) return null
        readBit() // sps_temporal_id_nesting_flag

        // profile_tier_level(1, maxSubLayersMinus1): 88 bits profile/constraints + 8 bits general_level_idc
        skipBits(96)
        if (maxSubLayersMinus1 > 0) {
            val subLayerProfilePresent = BooleanArray(maxSubLayersMinus1)
            val subLayerLevelPresent = BooleanArray(maxSubLayersMinus1)
            for (i in 0 until maxSubLayersMinus1) {
                subLayerProfilePresent[i] = readBit() == 1
                subLayerLevelPresent[i] = readBit() == 1
            }
            for (i in maxSubLayersMinus1 until 8) {
                skipBits(2)
            }
            for (i in 0 until maxSubLayersMinus1) {
                if (subLayerProfilePresent[i]) skipBits(88)
                if (subLayerLevelPresent[i]) skipBits(8)
            }
        }

        readUe() // sps_seq_parameter_set_id
        val chromaFormatIdc = readUe()
        val separateColourPlane = if (chromaFormatIdc == 3) readBit() else 0
        val picWidth = readUe()
        val picHeight = readUe()

        var confLeft = 0
        var confRight = 0
        var confTop = 0
        var confBottom = 0
        if (readBit() == 1) {
            confLeft = readUe()
            confRight = readUe()
            confTop = readUe()
            confBottom = readUe()
        }

        val chromaArrayType = if (separateColourPlane == 0) chromaFormatIdc else 0
        val subWidthC = if (chromaArrayType == 1 || chromaArrayType == 2) 2 else 1
        val subHeightC = if (chromaArrayType == 1) 2 else 1
        val width = picWidth - (confLeft + confRight) * subWidthC
        val height = picHeight - (confTop + confBottom) * subHeightC
        if (width in 320..4096 && height in 240..4096) {
            width to height
        } else {
            null
        }
    }.getOrNull()
}

internal const val CODEC_H264 = 1
internal const val CODEC_HEVC = 2
internal const val PROFILE_HW_LOW_LATENCY = 0
internal const val PROFILE_HW_COMPAT = 1
internal const val PROFILE_SW_COMPAT = 2
