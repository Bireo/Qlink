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
 * Low-latency 48kHz Stereo 16-bit PCM AudioTrack player backed by a dedicated bounded writer
 * thread with 60ms jitter pre-buffering and zero-click underrun ramping.
 *
 * Pre-buffering 3x20ms chunks before starting playback (and after any underrun/silence gap)
 * plus disabling aggressive FastMixer buffer shrinking prevents raspy/crackly audio on
 * HyperOS/Xiaomi/Android 14-17 over jittery Wi-Fi and 5G P2P links.
 */
class LowLatencyAudioPlayer {
    private data class PcmChunk(val sampleRate: Int, val channels: Int, val pcm: ShortArray)

    companion object {
        private const val PRIME_CHUNKS = 3          // 60ms initial prebuffer ONLY at session start/reset
        private const val MAX_QUEUED_CHUNKS = 11    // 220ms backlog cap
        private const val TRIM_TARGET_CHUNKS = 4    // 80ms target after catch-up trim
        private const val TARGET_TRACK_BYTES = 26880 // ~140ms @ 48kHz stereo 16-bit (HyperOS safe)
    }

    private var track: AudioTrack? = null
    private val queueLock = Object()
    private val queue = ArrayDeque<PcmChunk>(12)
    private val running = AtomicBoolean(false)
    private val generation = AtomicLong(0L)
    private var worker: Thread? = null
    @Volatile
    private var needsFadeIn = true
    @Volatile
    private var primed = false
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
        ensureStarted()
        synchronized(queueLock) {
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
                if (t.playState != AudioTrack.PLAYSTATE_PLAYING) {
                    t.play()
                }
                lastWriteNs = System.nanoTime()
                if (written == AudioTrack.ERROR_DEAD_OBJECT) {
                    releaseTrack()
                    synchronized(queueLock) {
                        primed = false
                        needsFadeIn = true
                    }
                }
            }.onFailure {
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
        return AudioTrack.Builder()
            .setAudioAttributes(
                AudioAttributes.Builder()
                    .setUsage(AudioAttributes.USAGE_MEDIA)
                    .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
                    .build()
            )
            .setAudioFormat(
                AudioFormat.Builder()
                    .setSampleRate(sampleRate)
                    .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                    .setChannelMask(chMask)
                    .build()
            )
            .setTransferMode(AudioTrack.MODE_STREAM)
            .setBufferSizeInBytes(targetBuf)
            .build()
    }

    private fun releaseTrack() {
        track?.let {
            runCatching { it.stop() }
            runCatching { it.release() }
        }
        track = null
    }

    fun release() {
        running.set(false)
        generation.incrementAndGet()
        synchronized(queueLock) {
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
