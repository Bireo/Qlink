package io.qlink.viewer

import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioTrack
import android.os.Build
import android.os.Process
import java.util.ArrayDeque
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong

/**
 * 低延迟 48kHz 立体声 16-bit PCM AudioTrack 播放器（API 26+ 支持 `PERFORMANCE_MODE_LOW_LATENCY`，
 * 并在 ROM 不兼容或写入异常时自动回退至 `PERFORMANCE_MODE_NONE`），搭配 2 帧首帧预缓冲、
 * 6 帧队列上限与 3ms de-click 淡入斜坡，兼顾超低音频延迟与无爆音体验。
 */
class LowLatencyAudioPlayer {
    private data class PcmChunk(val sampleRate: Int, val channels: Int, val pcm: ShortArray)

    companion object {
        private const val PRIME_CHUNKS = 2          // 40ms 首帧预缓冲（收紧冷启动延迟）
        private const val MAX_QUEUED_CHUNKS = 6     // 120ms 队列积压上限
        private const val TRIM_TARGET_CHUNKS = 2    // 40ms 追帧裁剪目标
        private const val TARGET_TRACK_BYTES = 26880 // ~140ms @ 48kHz stereo 16-bit (HyperOS safe)
    }

    private var track: AudioTrack? = null
    private val queueLock = Object()
    private val queue = ArrayDeque<PcmChunk>(6)
    private val running = AtomicBoolean(false)
    private val retired = AtomicBoolean(false)
    private val generation = AtomicLong(0L)
    private var worker: Thread? = null
    @Volatile
    private var needsFadeIn = true
    @Volatile
    private var primed = false
    @Volatile
    private var forceStandardPerfMode = false
    private var lastWriteNs: Long = 0L
    private var lastUnderrunCount: Int = 0

    fun resetForNewSession() {
        generation.incrementAndGet()
        synchronized(queueLock) {
            queue.clear()
            primed = false
            needsFadeIn = true
            queueLock.notifyAll()
        }
    }

    fun writePcm(sampleRate: Int, channels: Int, pcm: ShortArray) {
        if (pcm.isEmpty()) return
        synchronized(queueLock) {
            if (retired.get()) return
            ensureStarted()
            if (queue.size >= MAX_QUEUED_CHUNKS) {
                while (queue.size >= TRIM_TARGET_CHUNKS) {
                    queue.pollFirst()
                }
                needsFadeIn = true
            }
            queue.addLast(PcmChunk(sampleRate, channels, pcm))
            if (!primed && queue.size >= PRIME_CHUNKS) {
                primed = true
                needsFadeIn = true
            }
            if (primed) {
                queueLock.notifyAll()
            }
        }
    }

    private fun ensureStarted() {
        if (running.compareAndSet(false, true)) {
            worker = Thread({ playLoop() }, "qlink-audio-out").apply {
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
                        queueLock.wait(40)
                    } catch (_: InterruptedException) {
                        return@synchronized null
                    }
                }
                if (!running.get() || generation.get() != activeGen) null else queue.pollFirst()
            }
            if (chunk == null) continue
            runCatching {
                val created = (track == null)
                val t = track ?: createTrack(chunk.sampleRate, chunk.channels).also {
                    track = it
                    lastUnderrunCount = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) it.underrunCount else 0
                }
                val nowNs = System.nanoTime()
                val genuineGap = lastWriteNs > 0L && (nowNs - lastWriteNs) >= 150_000_000L
                val hwUnderrun = if (!created && Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) {
                    val cur = t.underrunCount
                    val happened = cur > lastUnderrunCount
                    lastUnderrunCount = cur
                    happened
                } else {
                    false
                }
                val applyFade = needsFadeIn || created || genuineGap || hwUnderrun
                needsFadeIn = false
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
                // Write blocking on dedicated audio thread; start playback only AFTER the first chunk
                // is written into the pre-buffered AudioTrack so hardware never starts dry.
                val written = t.write(chunk.pcm, 0, chunk.pcm.size, AudioTrack.WRITE_BLOCKING)
                if (written < 0) {
                    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O && !forceStandardPerfMode) {
                        forceStandardPerfMode = true
                    }
                    releaseTrack()
                    synchronized(queueLock) {
                        primed = false
                        needsFadeIn = true
                    }
                    return@runCatching
                }
                if (t.playState != AudioTrack.PLAYSTATE_PLAYING) {
                    t.play()
                }
                lastWriteNs = System.nanoTime()
            }.onFailure {
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O && !forceStandardPerfMode) {
                    forceStandardPerfMode = true
                }
                releaseTrack()
                synchronized(queueLock) {
                    primed = false
                    needsFadeIn = true
                }
            }
        }
        releaseTrack()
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
        track?.let {
            runCatching { it.stop() }
            runCatching { it.release() }
        }
        track = null
    }

    fun release() {
        synchronized(queueLock) {
            if (!retired.compareAndSet(false, true)) return
            running.set(false)
            generation.incrementAndGet()
            queue.clear()
            primed = false
            queueLock.notifyAll()
        }
        val t = worker
        worker = null
        if (t != null && t !== Thread.currentThread()) {
            runCatching { t.join(150) }
        }
        releaseTrack()
    }
}
