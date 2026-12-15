package io.qlink.viewer.host

import android.Manifest
import android.content.Context
import android.content.pm.PackageManager
import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioPlaybackCaptureConfiguration
import android.media.AudioRecord
import android.media.MediaRecorder
import android.media.projection.MediaProjection
import android.os.Build
import android.util.Log
import androidx.core.content.ContextCompat
import java.util.concurrent.atomic.AtomicBoolean

/**
 * Captures 48kHz stereo PCM audio from the hosted Android device:
 * - Android 10+ (API 29+): Uses `AudioPlaybackCaptureConfiguration` when MediaProjection is available
 *   to stream device playback audio cleanly to the Viewer.
 * - Optional microphone talk mode (when RECORD_AUDIO is granted) for bidirectional voice assistance.
 */
class AndroidHostAudioCapture(
    private val context: Context,
    private val mediaProjection: MediaProjection?,
    private val onPcmFrame: (sampleRate: Int, channels: Int, pcm: ShortArray, count: Int) -> Unit,
) {
    companion object {
        private const val TAG = "AndroidHostAudioCap"
        private const val SAMPLE_RATE = 48_000
        private const val FRAME_SAMPLES_STEREO = 960 * 2 // 20ms @ 48kHz stereo
    }

    private val running = AtomicBoolean(false)
    @Volatile private var record: AudioRecord? = null
    @Volatile private var worker: Thread? = null

    fun start(includeMicrophoneFallback: Boolean = true) {
        if (running.getAndSet(true)) return
        val hasMicPerm = ContextCompat.checkSelfPermission(context, Manifest.permission.RECORD_AUDIO) ==
            PackageManager.PERMISSION_GRANTED
        if (!hasMicPerm) {
            running.set(false)
            return
        }

        val rec = buildAudioRecord(includeMicrophoneFallback) ?: run {
            running.set(false)
            return
        }
        record = rec
        worker = Thread({
            val buf = ShortArray(FRAME_SAMPLES_STEREO)
            runCatching { rec.startRecording() }.onFailure {
                Log.w(TAG, "AudioRecord start failed", it)
                running.set(false)
                return@Thread
            }
            while (running.get()) {
                val n = runCatching { rec.read(buf, 0, buf.size) }.getOrDefault(-1)
                if (n > 0) {
                    onPcmFrame(SAMPLE_RATE, 2, buf, n)
                } else if (n < 0) {
                    break
                }
            }
            runCatching { rec.stop() }
            runCatching { rec.release() }
        }, "QlinkHostAudioCap").apply { start() }
    }

    fun stop() {
        if (!running.getAndSet(false)) return
        val w = worker
        worker = null
        runCatching { record?.stop() }
        if (w != null && w !== Thread.currentThread()) {
            runCatching { w.join(150) }
        }
        runCatching { record?.release() }
        record = null
    }

    @Suppress("MissingPermission")
    private fun buildAudioRecord(includeMicFallback: Boolean): AudioRecord? {
        val minBuf = AudioRecord.getMinBufferSize(
            SAMPLE_RATE,
            AudioFormat.CHANNEL_IN_STEREO,
            AudioFormat.ENCODING_PCM_16BIT,
        ).coerceAtLeast(FRAME_SAMPLES_STEREO * 4)

        val fmt = AudioFormat.Builder()
            .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
            .setSampleRate(SAMPLE_RATE)
            .setChannelMask(AudioFormat.CHANNEL_IN_STEREO)
            .build()

        val proj = mediaProjection
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q && proj != null) {
            val playbackRec = runCatching {
                val cfg = AudioPlaybackCaptureConfiguration.Builder(proj)
                    .addMatchingUsage(AudioAttributes.USAGE_MEDIA)
                    .addMatchingUsage(AudioAttributes.USAGE_GAME)
                    .addMatchingUsage(AudioAttributes.USAGE_UNKNOWN)
                    .build()
                AudioRecord.Builder()
                    .setAudioFormat(fmt)
                    .setBufferSizeInBytes(minBuf)
                    .setAudioPlaybackCaptureConfig(cfg)
                    .build()
                    .takeIf { it.state == AudioRecord.STATE_INITIALIZED }
            }.getOrNull()
            if (playbackRec != null) return playbackRec
        }

        if (!includeMicFallback) return null
        return runCatching {
            AudioRecord.Builder()
                .setAudioSource(MediaRecorder.AudioSource.VOICE_COMMUNICATION)
                .setAudioFormat(fmt)
                .setBufferSizeInBytes(minBuf)
                .build()
                .takeIf { it.state == AudioRecord.STATE_INITIALIZED }
        }.getOrNull()
    }
}
