package io.qlink.viewer.host

import android.content.Context
import android.hardware.display.DisplayManager
import android.hardware.display.VirtualDisplay
import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaFormat
import android.media.projection.MediaProjection
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.HandlerThread
import android.util.DisplayMetrics
import android.util.Log
import android.view.Surface
import android.view.WindowManager
import java.util.concurrent.atomic.AtomicBoolean

/**
 * Zero-copy Android MediaProjection -> VirtualDisplay -> MediaCodec (H.264) Surface encoder.
 *
 * - Keeps MediaProjection alive in idle standby (no MediaCodec running) when no Viewer is connected
 *   to satisfy Android 14+ single-use MediaProjection grant rules with near-zero idle battery burn.
 * - Prepends cached SPS/PPS (`BUFFER_FLAG_CODEC_CONFIG`) to every IDR keyframe so mobile & desktop
 *   decoders recover immediately on connect, orientation switch, or packet loss.
 * - Listens to DisplayManager orientation changes and hot-rebuilds VirtualDisplay + IDR.
 */
class AndroidScreenEncoder(
    private val context: Context,
    private val mediaProjection: MediaProjection,
    private val onEncodedFrame: (codec: Int, keyframe: Boolean, rtpTs90k: Int, rotationDeg: Int, data: ByteArray, length: Int) -> Unit,
    private val onDimensionsChanged: (width: Int, height: Int, rotationDeg: Int) -> Unit,
    private val onProjectionStopped: () -> Unit,
) {
    companion object {
        private const val TAG = "AndroidScreenEncoder"
        private const val MIME_H264 = MediaFormat.MIMETYPE_VIDEO_AVC
        private const val MAX_LONG_EDGE = 1280
    }

    private val encoderThread = HandlerThread("QlinkScreenEnc").apply { start() }
    private val encoderHandler = Handler(encoderThread.looper)
    private val displayManager = context.getSystemService(Context.DISPLAY_SERVICE) as DisplayManager
    private val windowManager = context.getSystemService(Context.WINDOW_SERVICE) as WindowManager

    private val active = AtomicBoolean(false)
    private val released = AtomicBoolean(false)

    @Volatile private var codec: MediaCodec? = null
    @Volatile private var inputSurface: Surface? = null
    @Volatile private var virtualDisplay: VirtualDisplay? = null
    @Volatile private var drainThread: Thread? = null
    @Volatile private var cachedCsd: ByteArray? = null

    @Volatile var currentWidth: Int = 720
        private set
    @Volatile var currentHeight: Int = 1280
        private set
    @Volatile var currentRotationDeg: Int = 0
        private set
    @Volatile private var currentBitrateKbps: Int = 4000
    @Volatile private var currentFps: Int = 60

    private val projectionCallback = object : MediaProjection.Callback() {
        override fun onStop() {
            Log.i(TAG, "MediaProjection stopped by system/user")
            stopStreaming()
            onProjectionStopped()
        }
    }

    private val displayListener = object : DisplayManager.DisplayListener {
        override fun onDisplayAdded(displayId: Int) {}
        override fun onDisplayRemoved(displayId: Int) {}
        override fun onDisplayChanged(displayId: Int) {
            if (displayId != android.view.Display.DEFAULT_DISPLAY || !active.get()) return
            val (_, _, rot) = probeDisplayMetrics()
            if (rot != currentRotationDeg) {
                encoderHandler.post {
                    if (active.get() && !released.get()) {
                        rebuildEncoderPipeline()
                    }
                }
            }
        }
    }

    init {
        mediaProjection.registerCallback(projectionCallback, encoderHandler)
        displayManager.registerDisplayListener(displayListener, encoderHandler)
        val (w, h, rot) = probeDisplayMetrics()
        currentWidth = w
        currentHeight = h
        currentRotationDeg = rot
    }

    fun startStreaming(initialBitrateKbps: Int = 4000, initialFps: Int = 60) {
        if (released.get()) return
        currentBitrateKbps = initialBitrateKbps.coerceIn(800, 12_000)
        currentFps = initialFps.coerceIn(15, 60)
        if (active.getAndSet(true)) {
            requestKeyFrame()
            return
        }
        encoderHandler.post {
            if (active.get() && !released.get()) {
                rebuildEncoderPipeline()
            }
        }
    }

    fun stopStreaming() {
        if (!active.getAndSet(false)) return
        encoderHandler.post { teardownCodecAndDisplay() }
    }

    fun updateEncoderConfig(bitrateKbps: Int, fps: Int, requestIdr: Boolean) {
        val clampedBr = bitrateKbps.coerceIn(600, 12_000)
        currentBitrateKbps = clampedBr
        currentFps = fps.coerceIn(15, 60)
        encoderHandler.post {
            val c = codec ?: return@post
            runCatching {
                val params = Bundle().apply {
                    putInt(MediaCodec.PARAMETER_KEY_VIDEO_BITRATE, clampedBr * 1000)
                    if (requestIdr) {
                        putInt(MediaCodec.PARAMETER_KEY_REQUEST_SYNC_FRAME, 0)
                    }
                }
                c.setParameters(params)
            }
        }
    }

    fun requestKeyFrame() {
        encoderHandler.post {
            val c = codec ?: return@post
            runCatching {
                val params = Bundle().apply {
                    putInt(MediaCodec.PARAMETER_KEY_REQUEST_SYNC_FRAME, 0)
                }
                c.setParameters(params)
            }
        }
    }

    fun release() {
        if (released.getAndSet(true)) return
        active.set(false)
        runCatching { displayManager.unregisterDisplayListener(displayListener) }
        runCatching { mediaProjection.unregisterCallback(projectionCallback) }
        encoderHandler.post {
            teardownCodecAndDisplay()
            runCatching { mediaProjection.stop() }
            encoderThread.quitSafely()
        }
    }

    private fun probeDisplayMetrics(): Triple<Int, Int, Int> {
        val rawW: Int
        val rawH: Int
        val rotIndex: Int
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            val bounds = windowManager.currentWindowMetrics.bounds
            rawW = bounds.width().coerceAtLeast(320)
            rawH = bounds.height().coerceAtLeast(320)
            @Suppress("DEPRECATION")
            rotIndex = displayManager.getDisplay(android.view.Display.DEFAULT_DISPLAY)?.rotation ?: Surface.ROTATION_0
        } else {
            val dm = DisplayMetrics()
            @Suppress("DEPRECATION")
            val disp = windowManager.defaultDisplay
            @Suppress("DEPRECATION")
            disp.getRealMetrics(dm)
            rawW = dm.widthPixels.coerceAtLeast(320)
            rawH = dm.heightPixels.coerceAtLeast(320)
            rotIndex = disp.rotation
        }
        val rotDeg = when (rotIndex) {
            Surface.ROTATION_90 -> 90
            Surface.ROTATION_180 -> 180
            Surface.ROTATION_270 -> 270
            else -> 0
        }
        // Scale down to <= 1280px long edge aligned to 16px for universal HW encoder stability
        val longEdge = maxOf(rawW, rawH)
        val scale = if (longEdge > MAX_LONG_EDGE) MAX_LONG_EDGE.toFloat() / longEdge.toFloat() else 1f
        val encW = ((rawW * scale).toInt() and 0xFFFFFFF0.toInt()).coerceAtLeast(320)
        val encH = ((rawH * scale).toInt() and 0xFFFFFFF0.toInt()).coerceAtLeast(320)
        return Triple(encW, encH, rotDeg)
    }

    private fun rebuildEncoderPipeline() {
        teardownCodecAndDisplay()
        if (!active.get() || released.get()) return

        val (w, h, rot) = probeDisplayMetrics()
        currentWidth = w
        currentHeight = h
        currentRotationDeg = rot
        cachedCsd = null
        onDimensionsChanged(w, h, rot)

        val fmt = MediaFormat.createVideoFormat(MIME_H264, w, h).apply {
            setInteger(MediaFormat.KEY_COLOR_FORMAT, MediaCodecInfo.CodecCapabilities.COLOR_FormatSurface)
            setInteger(MediaFormat.KEY_BIT_RATE, currentBitrateKbps * 1000)
            setInteger(MediaFormat.KEY_FRAME_RATE, currentFps)
            setInteger(MediaFormat.KEY_I_FRAME_INTERVAL, 2)
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                setInteger(MediaFormat.KEY_PREPEND_HEADER_TO_SYNC_FRAMES, 1)
            }
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
            }
            setInteger(MediaFormat.KEY_REPEAT_PREVIOUS_FRAME_AFTER, 100_000) // 100ms repeat on static screens
        }

        val mc = runCatching {
            MediaCodec.createEncoderByType(MIME_H264).apply {
                configure(fmt, null, null, MediaCodec.CONFIGURE_FLAG_ENCODE)
            }
        }.onFailure {
            Log.e(TAG, "Failed to configure MediaCodec H264 ${w}x${h}", it)
        }.getOrNull() ?: return

        val surface = mc.createInputSurface()
        mc.start()

        val dpi = context.resources.displayMetrics.densityDpi.coerceIn(160, 480)
        val vd = runCatching {
            mediaProjection.createVirtualDisplay(
                "QlinkHostDisplay",
                w,
                h,
                dpi,
                DisplayManager.VIRTUAL_DISPLAY_FLAG_AUTO_MIRROR,
                surface,
                null,
                encoderHandler,
            )
        }.onFailure {
            Log.e(TAG, "createVirtualDisplay failed", it)
        }.getOrNull()

        if (vd == null) {
            runCatching { mc.stop(); mc.release(); surface.release() }
            return
        }

        codec = mc
        inputSurface = surface
        virtualDisplay = vd

        val drainer = Thread({ drainLoop(mc) }, "QlinkEncDrain").apply { start() }
        drainThread = drainer
    }

    private fun drainLoop(mc: MediaCodec) {
        val info = MediaCodec.BufferInfo()
        while (active.get() && !released.get() && codec === mc) {
            val outIdx = runCatching { mc.dequeueOutputBuffer(info, 20_000L) }.getOrDefault(-1)
            if (outIdx >= 0) {
                val buf = runCatching { mc.getOutputBuffer(outIdx) }.getOrNull()
                if (buf != null && info.size > 0) {
                    buf.position(info.offset)
                    buf.limit(info.offset + info.size)
                    val chunk = ByteArray(info.size)
                    buf.get(chunk)

                    val isConfig = (info.flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG) != 0
                    val isKey = (info.flags and MediaCodec.BUFFER_FLAG_KEY_FRAME) != 0

                    if (isConfig) {
                        cachedCsd = chunk
                    } else {
                        val rtpTs = ((info.presentationTimeUs * 90L) / 1000L).toInt()
                        val payload = if (isKey && cachedCsd != null && !startsWithSps(chunk)) {
                            val csd = cachedCsd!!
                            ByteArray(csd.size + chunk.size).also { out ->
                                System.arraycopy(csd, 0, out, 0, csd.size)
                                System.arraycopy(chunk, 0, out, csd.size, chunk.size)
                            }
                        } else {
                            chunk
                        }
                        onEncodedFrame(1, isKey, rtpTs, currentRotationDeg, payload, payload.size)
                    }
                }
                runCatching { mc.releaseOutputBuffer(outIdx, false) }
            }
        }
    }

    private fun startsWithSps(data: ByteArray): Boolean {
        if (data.size < 5) return false
        val nalOffset = if (data[0] == 0.toByte() && data[1] == 0.toByte() && data[2] == 0.toByte() && data[3] == 1.toByte()) {
            4
        } else if (data[0] == 0.toByte() && data[1] == 0.toByte() && data[2] == 1.toByte()) {
            3
        } else {
            return false
        }
        return (data[nalOffset].toInt() and 0x1F) == 7
    }

    private fun teardownCodecAndDisplay() {
        val oldCodec = codec
        codec = null
        val oldThread = drainThread
        drainThread = null
        if (oldThread != null && oldThread !== Thread.currentThread()) {
            runCatching { oldThread.join(150) }
        }
        virtualDisplay?.let { runCatching { it.release() } }
        virtualDisplay = null
        oldCodec?.let {
            runCatching { it.stop() }
            runCatching { it.release() }
        }
        inputSurface?.let { runCatching { it.release() } }
        inputSurface = null
    }
}
