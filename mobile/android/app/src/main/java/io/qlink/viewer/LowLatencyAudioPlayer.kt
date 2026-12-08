package io.qlink.viewer

import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioTrack
import android.os.SystemClock
import java.util.ArrayDeque
import java.util.concurrent.atomic.AtomicBoolean

/**
 * Low-latency 48kHz Stereo 16-bit PCM AudioTrack player backed by a dedicated bounded writer
 * thread so JNI / Tokio callbacks and UI thread teardown NEVER block or deadlock.
 */
class LowLatencyAudioPlayer {
    private data class PcmChunk(val sampleRate: Int, val channels: Int, val pcm: ShortArray)

    private val trackLock = Object()
    private var track: AudioTrack? = null
    private var trackSampleRate: Int = 0
    private var trackChannels: Int = 0
    private val queueLock = Object()
    private val queue = ArrayDeque<PcmChunk>(16)
    private val running = AtomicBoolean(false)
    private var worker: Thread? = null
    @Volatile
    private var needsFadeIn = true
    @Volatile
    private var lastWriteUptimeMs = 0L

    fun writePcm(sampleRate: Int, channels: Int, pcm: ShortArray) {
        if (pcm.isEmpty()) return
        ensureStarted()
        val nowMs = SystemClock.elapsedRealtime()
        synchronized(queueLock) {
            // Only ramp fade-in after genuine >=140ms silence or queue overflow drop (never on normal 20ms boundaries!)
            if (lastWriteUptimeMs == 0L || nowMs - lastWriteUptimeMs >= 140L) {
                needsFadeIn = true
            }
            lastWriteUptimeMs = nowMs
            // Keep at most ~280ms (14x 20ms chunks) queued so 5G jitter bursts never chop audio
            if (queue.size >= 14) {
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
                val t = synchronized(trackLock) {
                    val cur = track
                    if (cur != null && trackSampleRate == chunk.sampleRate && trackChannels == chunk.channels) {
                        cur
                    } else {
                        releaseTrackLocked()
                        createTrack(chunk.sampleRate, chunk.channels).also {
                            track = it
                            trackSampleRate = chunk.sampleRate
                            trackChannels = chunk.channels
                        }
                    }
                }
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
                if (written == AudioTrack.ERROR_DEAD_OBJECT || written < 0) {
                    synchronized(trackLock) { releaseTrackLocked() }
                }
            }.onFailure {
                synchronized(trackLock) { releaseTrackLocked() }
            }
        }
        synchronized(trackLock) { releaseTrackLocked() }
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

    private fun releaseTrackLocked() {
        track?.let {
            runCatching { it.pause() }
            runCatching { it.flush() }
            runCatching { it.stop() }
            runCatching { it.release() }
        }
        track = null
        trackSampleRate = 0
        trackChannels = 0
    }

    fun release() {
        running.set(false)
        lastWriteUptimeMs = 0L
        synchronized(queueLock) {
            queue.clear()
            queueLock.notifyAll()
        }
        // Unblock any in-flight WRITE_BLOCKING call safely via pause/flush before joining worker.
        synchronized(trackLock) {
            track?.let {
                runCatching { it.pause() }
                runCatching { it.flush() }
            }
        }
        val t = worker
        worker = null
        if (t != null && t !== Thread.currentThread()) {
            t.interrupt()
            runCatching { t.join(250) }
        }
        synchronized(trackLock) { releaseTrackLocked() }
    }
}
