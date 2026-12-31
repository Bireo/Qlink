package io.qlink.viewer

import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioTrack
import android.os.Build
import android.os.Process
import java.util.ArrayDeque
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong
import java.util.concurrent.locks.LockSupport

// The worker thread is the sole owner of this sink, including disposal.
internal interface PcmPlaybackSink {
    val underrunCount: Int
    fun write(pcm: ShortArray, offset: Int, count: Int): Int
    fun startIfNeeded()
    fun dispose()
}

private class AndroidPcmPlaybackSink(private val track: AudioTrack) : PcmPlaybackSink {
    override val underrunCount: Int get() =
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) track.underrunCount else 0
    override fun write(pcm: ShortArray, offset: Int, count: Int): Int =
        track.write(pcm, offset, count, AudioTrack.WRITE_NON_BLOCKING)
    override fun startIfNeeded() {
        if (track.playState != AudioTrack.PLAYSTATE_PLAYING) track.play()
    }
    override fun dispose() {
        // stop() on a streaming track drains queued audio; do not play a retired session's tail.
        try {
            runCatching { track.pause() }
            runCatching { track.flush() }
        } finally {
            track.release()
        }
    }
}

/**
 * 低延迟 48kHz 立体声 16-bit PCM AudioTrack 播放器（API 26+ 支持 `PERFORMANCE_MODE_LOW_LATENCY`，
 * 并在 ROM 不兼容或写入异常时自动回退至 `PERFORMANCE_MODE_NONE`），搭配 2 帧首帧预缓冲、
 * 6 帧队列上限与 3ms de-click 淡入斜坡，兼顾超低音频延迟与无爆音体验。
 */
class LowLatencyAudioPlayer internal constructor(
    private val sinkFactory: ((Int, Int) -> PcmPlaybackSink)?
) {
    constructor() : this(null)

    private data class PcmChunk(val sampleRate: Int, val channels: Int, val pcm: ShortArray)

    companion object {
        private const val PRIME_CHUNKS = 2          // 40ms 首帧预缓冲（收紧冷启动延迟）
        private const val MAX_QUEUED_CHUNKS = 6     // 120ms 队列积压上限
        private const val TRIM_TARGET_CHUNKS = 2    // 40ms 追帧裁剪目标
        private const val TARGET_TRACK_BYTES = 26880 // ~140ms @ 48kHz stereo 16-bit (HyperOS safe)
    }

    // Accessed only by the audio worker; release() never touches a live track.
    private var track: PcmPlaybackSink? = null
    private val queueLock = Object()
    private val queue = ArrayDeque<PcmChunk>(6)
    private val running = AtomicBoolean(false)
    private val retired = AtomicBoolean(false)
    private val generation = AtomicLong(0L)
    private var worker: Thread? = null
    private val needsFadeIn = AtomicBoolean(true)
    @Volatile
    private var primed = false
    private var forceStandardPerfMode = false
    private var lastWriteNs: Long = 0L
    private var lastUnderrunCount: Int = 0

    fun resetForNewSession() {
        synchronized(queueLock) {
            if (retired.get()) return
            generation.incrementAndGet()
            LockSupport.unpark(worker)
            queue.clear()
            primed = false
            needsFadeIn.set(true)
            queueLock.notifyAll()
        }
    }

    fun writePcm(sampleRate: Int, channels: Int, pcm: ShortArray) {
        if (pcm.isEmpty() || channels !in 1..2 || sampleRate <= 0 || pcm.size % channels != 0) return
        synchronized(queueLock) {
            if (retired.get()) return
            ensureStarted()
            if (queue.size >= MAX_QUEUED_CHUNKS) {
                while (queue.size >= TRIM_TARGET_CHUNKS) {
                    queue.pollFirst()
                }
                needsFadeIn.set(true)
            }
            queue.addLast(PcmChunk(sampleRate, channels, pcm))
            if (!primed && queue.size >= PRIME_CHUNKS) {
                primed = true
                needsFadeIn.set(true)
            }
            if (primed) {
                queueLock.notifyAll()
            }
        }
    }

    private fun ensureStarted() {
        if (running.compareAndSet(false, true)) {
            worker = Thread({ try { playLoop() } finally { releaseTrack() } }, "qlink-audio-out").apply {
                isDaemon = true
                start()
            }
        }
    }

    private fun playLoop() {
        runCatching { Process.setThreadPriority(Process.THREAD_PRIORITY_AUDIO) }
        var activeGen = generation.get()
        while (running.get()) {
            val curGen = generation.get()
            if (curGen != activeGen) {
                activeGen = curGen
                releaseTrack()
                lastWriteNs = 0L
            }
            val chunk: PcmChunk? = synchronized(queueLock) {
                while (running.get() && (!primed || queue.isEmpty()) && generation.get() == activeGen) {
                    try {
                        queueLock.wait()
                    } catch (_: InterruptedException) {
                        return@synchronized null
                    }
                }
                if (!running.get() || generation.get() != activeGen) null else queue.pollFirst()
            }
            if (chunk == null || !running.get() || generation.get() != activeGen) continue
            runCatching {
                val created = (track == null)
                val t = track ?: (sinkFactory?.invoke(chunk.sampleRate, chunk.channels)
                    ?: AndroidPcmPlaybackSink(createTrack(chunk.sampleRate, chunk.channels))).also {
                    track = it
                    lastUnderrunCount = it.underrunCount
                }
                val nowNs = System.nanoTime()
                val genuineGap = lastWriteNs > 0L && (nowNs - lastWriteNs) >= 150_000_000L
                val hwUnderrun = if (!created) {
                    val cur = t.underrunCount
                    val happened = cur > lastUnderrunCount
                    lastUnderrunCount = cur
                    happened
                } else {
                    false
                }
                val applyFade = needsFadeIn.getAndSet(false) || created || genuineGap || hwUnderrun
                if (applyFade) {
                    val ch = maxOf(1, chunk.channels)
                    val rampFrames = minOf(144, chunk.pcm.size / ch) // 3ms smooth de-click ramp
                    for (i in 0 until rampFrames) {
                        val g = i.toFloat() / rampFrames.toFloat()
                        for (c in 0 until ch) {
                            val idx = i * ch + c
                            chunk.pcm[idx] = (chunk.pcm[idx] * g).toInt().toShort()
                        }
                    }
                }
                var offset = 0
                var lastProgress = System.nanoTime()
                // AudioTrack.write(short[]) counts samples, not bytes. Retain the unwritten tail.
                // Non-blocking writes let this same owner cancel instead of racing release().
                while (offset < chunk.pcm.size && running.get() && generation.get() == activeGen) {
                    val remaining = chunk.pcm.size - offset
                    val n = t.write(chunk.pcm, offset, remaining)
                    if (n < 0 || n > remaining || n % chunk.channels != 0) {
                        throw IllegalStateException("AudioTrack write failed: $n")
                    }
                    if (n == 0) {
                        // A full device buffer is ordinary backpressure, not a successful write.
                        // This watchdog is for a persistently non-advancing sink, not a latency target.
                        if (System.nanoTime() - lastProgress >= 500_000_000L) {
                            throw IllegalStateException("AudioTrack made no progress")
                        }
                        // Estimate when room for the remaining frames becomes available.
                        // Avoid polling a full track every few ms for a regular 20 ms PCM chunk.
                        val audioNs = remaining.toLong() * 1_000_000_000L /
                            (chunk.sampleRate.toLong() * chunk.channels)
                        LockSupport.parkNanos(audioNs.coerceIn(2_000_000L, 20_000_000L))
                        continue
                    }
                    if (offset == 0 && running.get() && generation.get() == activeGen) t.startIfNeeded()
                    offset += n
                    lastProgress = System.nanoTime()
                    lastWriteNs = lastProgress
                }
            }.onFailure {
                // Retired generations must not change the next session's mode or queue.
                releaseTrack()
                lastWriteNs = 0L
                synchronized(queueLock) {
                    if (running.get() && generation.get() == activeGen) {
                        forceStandardPerfMode = true
                        primed = queue.size >= PRIME_CHUNKS
                        needsFadeIn.set(true)
                    }
                }
            }
        }
    }

    private fun createTrack(sampleRate: Int, channels: Int): AudioTrack {
        val chMask = if (channels == 1) AudioFormat.CHANNEL_OUT_MONO else AudioFormat.CHANNEL_OUT_STEREO
        val minBuf = AudioTrack.getMinBufferSize(sampleRate, chMask, AudioFormat.ENCODING_PCM_16BIT)
        val targetBuf = maxOf(minBuf * 2, TARGET_TRACK_BYTES)
        val attrs = AudioAttributes.Builder()
            .setUsage(AudioAttributes.USAGE_MEDIA)
            .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
            .build()
        val format = AudioFormat.Builder()
            .setSampleRate(sampleRate)
            .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
            .setChannelMask(chMask)
            .build()

        fun buildWithPerfMode(perfMode: Int?): AudioTrack {
            val builder = AudioTrack.Builder()
                .setAudioAttributes(attrs)
                .setAudioFormat(format)
                .setTransferMode(AudioTrack.MODE_STREAM)
                .setBufferSizeInBytes(targetBuf)
            if (perfMode != null && Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                builder.setPerformanceMode(perfMode)
            }
            return builder.build()
        }

        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O && !forceStandardPerfMode) {
            try {
                return buildWithPerfMode(AudioTrack.PERFORMANCE_MODE_LOW_LATENCY)
            } catch (_: Throwable) {
                // 部分 ROM 低延迟建轨异常时自动安全回退 PERFORMANCE_MODE_NONE
                forceStandardPerfMode = true
            }
        }
        return if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            buildWithPerfMode(AudioTrack.PERFORMANCE_MODE_NONE)
        } else {
            buildWithPerfMode(null)
        }
    }

    private fun releaseTrack() {
        val old = track
        track = null
        runCatching { old?.dispose() }
    }

    fun release() {
        synchronized(queueLock) {
            if (!retired.compareAndSet(false, true)) return
            running.set(false)
            generation.incrementAndGet()
            queue.clear()
            primed = false
            queueLock.notifyAll()
            LockSupport.unpark(worker)
            worker = null
        }
    }
}
