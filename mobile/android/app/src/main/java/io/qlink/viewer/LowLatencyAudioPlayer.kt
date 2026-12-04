package io.qlink.viewer

import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioTrack
import java.util.ArrayDeque
import java.util.concurrent.atomic.AtomicBoolean

/**
 * Low-latency 48kHz Stereo 16-bit PCM AudioTrack player backed by a dedicated bounded writer
 * thread so JNI / Tokio callbacks and UI thread teardown NEVER block or deadlock.
 */
class LowLatencyAudioPlayer {
    private data class PcmChunk(val sampleRate: Int, val channels: Int, val pcm: ShortArray)

    private var track: AudioTrack? = null
    private val queueLock = Object()
    private val queue = ArrayDeque<PcmChunk>(10)
    private val running = AtomicBoolean(false)
    private var worker: Thread? = null
    @Volatile
    private var needsFadeIn = true

    fun writePcm(sampleRate: Int, channels: Int, pcm: ShortArray) {
        if (pcm.isEmpty()) return
        ensureStarted()
        synchronized(queueLock) {
            // Keep at most ~160ms (8x 20ms chunks) queued so jitter bursts never truncate active waveforms
            if (queue.size >= 8) {
                queue.pollFirst()
                needsFadeIn = true
            }
            queue.addLast(PcmChunk(sampleRate, channels, pcm))
            queueLock.notifyAll()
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
        while (running.get()) {
            val chunk: PcmChunk? = synchronized(queueLock) {
                while (running.get() && queue.isEmpty()) {
                    needsFadeIn = true
                    try {
                        queueLock.wait(50)
                    } catch (_: InterruptedException) {
                        return@synchronized null
                    }
                }
                if (!running.get()) null else queue.pollFirst()
            }
            if (chunk == null) continue
            runCatching {
                val t = track ?: createTrack(chunk.sampleRate, chunk.channels).also { track = it }
                if (needsFadeIn) {
                    needsFadeIn = false
                    val ch = maxOf(1, chunk.channels)
                    val rampFrames = minOf(48, chunk.pcm.size / ch)
                    for (i in 0 until rampFrames) {
                        val g = i.toFloat() / rampFrames.toFloat()
                        for (c in 0 until ch) {
                            val idx = i * ch + c
                            chunk.pcm[idx] = (chunk.pcm[idx] * g).toInt().toShort()
                        }
                    }
                }
                // Use WRITE_BLOCKING on this dedicated playback thread so AudioTrack NEVER
                // truncates half of a 20ms PCM chunk into digital tearing!
                val written = t.write(chunk.pcm, 0, chunk.pcm.size, AudioTrack.WRITE_BLOCKING)
                if (written == AudioTrack.ERROR_DEAD_OBJECT) {
                    releaseTrack()
                }
            }.onFailure {
                releaseTrack()
            }
        }
        releaseTrack()
    }

    private fun createTrack(sampleRate: Int, channels: Int): AudioTrack {
        val chMask = if (channels == 1) AudioFormat.CHANNEL_OUT_MONO else AudioFormat.CHANNEL_OUT_STEREO
        val minBuf = AudioTrack.getMinBufferSize(sampleRate, chMask, AudioFormat.ENCODING_PCM_16BIT)
        // ~80ms buffer (15360B @ 48kHz stereo 16-bit) absorbs mobile Wi-Fi/5G jitter cleanly
        val targetBuf = maxOf(minBuf * 2, 15360)
        val audio = AudioTrack.Builder()
            .setAudioAttributes(
                AudioAttributes.Builder()
                    .setUsage(AudioAttributes.USAGE_MEDIA)
                    .setContentType(AudioAttributes.CONTENT_TYPE_MOVIE)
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
            .setPerformanceMode(AudioTrack.PERFORMANCE_MODE_LOW_LATENCY)
            .setBufferSizeInBytes(targetBuf)
            .build()
        audio.play()
        return audio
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
        synchronized(queueLock) {
            queue.clear()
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
