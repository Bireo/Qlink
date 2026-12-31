package io.qlink.viewer

import android.content.Context
import android.hardware.display.DisplayManager
import android.media.MediaCodecInfo
import android.media.MediaCodecList
import android.media.MediaFormat
import android.os.Build
import android.os.PowerManager
import android.util.DisplayMetrics
import android.view.Display
import android.view.WindowManager
import kotlin.math.roundToInt

/**
 * Probes real hardware video decode capabilities, physical display bounds, and thermal severity
 * on Android devices so Qlink v2.0 negotiates HEVC ONLY when a real hardware HEVC decoder exists.
 */
object CodecCapabilityProbe {
    const val CODEC_MASK_H264: Int = 1 shl 0
    const val CODEC_MASK_HEVC: Int = 1 shl 1

    // Negotiation ceilings, not a measurement: the display ceiling and maximum
    // coded size are independent. They do not promise real-time 4K at maxFps.
    data class ProbedVideoCaps(
        val codecMask: Int,
        val maxWidth: Int,
        val maxHeight: Int,
        val maxFps: Int,
        val hwHevcDecoderName: String?,
    )

    fun probe(context: Context): ProbedVideoCaps {
        // Query MediaCodecList ONCE to avoid redundant binder IPC during cold start.
        val codecInfos = runCatching {
            MediaCodecList(MediaCodecList.REGULAR_CODECS).codecInfos
        }.getOrDefault(emptyArray())
        val hwHevcName = findHardwareHevcDecoderName(codecInfos)
        val mask = if (hwHevcName != null) {
            CODEC_MASK_H264 or CODEC_MASK_HEVC
        } else {
            CODEC_MASK_H264
        }

        val (physW, physH, maxFps) = readDisplayBounds(context)
        // Ensure landscape orientation (long edge x short edge) for physical display fallback
        val dispLong = maxOf(physW, physH).coerceIn(1280, 3840)
        val dispShort = minOf(physW, physH).coerceIn(720, 2160)
        // Probe REAL hardware decoder 4K support so UHD / Original / 4K presets are NEVER clamped
        // by a phone's physical short edge (e.g. 1080px / 1179px) on capable SoCs!
        val hw4kSupported = supportsHardware4kDecode(hwHevcName, codecInfos)
        val capW = if (hw4kSupported) 3840 else dispLong
        val capH = if (hw4kSupported) 2160 else dispShort
        return ProbedVideoCaps(
            codecMask = mask,
            maxWidth = capW,
            maxHeight = capH,
            maxFps = displayRateCeiling(maxFps),
            hwHevcDecoderName = hwHevcName,
        )
    }

    internal fun displayRateCeiling(refresh: Int): Int =
        (if (refresh > 0) refresh else 60).coerceIn(15, 165)

    internal fun hardwareCandidateName(name: String, accelerated: Boolean?, softwareOnly: Boolean?): Boolean {
        if (name.isBlank() || name.startsWith("c2.android.", true) || name.startsWith("OMX.google.", true) ||
            name.contains(".sw.", true) || name.endsWith(".secure", true) || name.contains(".secure.", true)) {
            return false
        }
        // API 26–28 do not expose these flags: the legacy name heuristic is
        // compatibility evidence only, not proof of hardware throughput.
        return accelerated != false && softwareOnly != true
    }

    private fun hardwareCaps(info: MediaCodecInfo, mime: String): MediaCodecInfo.CodecCapabilities? {
        try {
            if (info.isEncoder || info.supportedTypes.none { it.equals(mime, true) }) return null
            val ok = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                hardwareCandidateName(info.name, info.isHardwareAccelerated, info.isSoftwareOnly)
            } else {
                hardwareCandidateName(info.name, null, null)
            }
            if (!ok) return null
            return info.getCapabilitiesForType(mime)?.takeUnless {
                it.isFeatureRequired(MediaCodecInfo.CodecCapabilities.FEATURE_SecurePlayback)
            }
        } catch (_: RuntimeException) {
            // Failure for one vendor component must not hide all subsequent components.
            return null
        }
    }

    internal fun adaptiveBounds(info: MediaCodecInfo, mime: String, width: Int, height: Int, profile: Int): AdaptiveBounds? {
        // Inspect the codec instance we actually configured, never a different
        // decoder from the registry. Upper width and height are not a supported pair.
        val caps = info.getCapabilitiesForType(mime) ?: return null
        val video = caps.videoCapabilities ?: return null
        return computeAdaptiveFormatBounds(width, height, profile,
            caps.isFeatureSupported(MediaCodecInfo.CodecCapabilities.FEATURE_AdaptivePlayback),
            video.supportedWidths.upper, video.supportedHeights.upper, video::isSizeSupported)
    }

    fun supportsHardware4kDecode(
        hwHevcName: String? = findHardwareHevcDecoderName(),
        cachedInfos: Array<MediaCodecInfo>? = null,
    ): Boolean {
        return runCatching {
            val infos = cachedInfos ?: MediaCodecList(MediaCodecList.REGULAR_CODECS).codecInfos
            val mime = if (hwHevcName != null) MediaFormat.MIMETYPE_VIDEO_HEVC else MediaFormat.MIMETYPE_VIDEO_AVC
            infos.any { info ->
                if (hwHevcName != null && !info.name.equals(hwHevcName, true)) return@any false
                val caps = hardwareCaps(info, mime) ?: return@any false
                try { caps.videoCapabilities?.isSizeSupported(3840, 2160) == true } catch (_: RuntimeException) { false }
            }
        }.getOrDefault(false)
    }

    fun findHardwareHevcDecoderName(cachedInfos: Array<MediaCodecInfo>? = null): String? {
        return runCatching {
            val infos = cachedInfos ?: MediaCodecList(MediaCodecList.REGULAR_CODECS).codecInfos
            infos.firstOrNull { hardwareCaps(it, MediaFormat.MIMETYPE_VIDEO_HEVC) != null }?.name
        }.getOrNull()
    }

    internal fun thermalLevel(status: Int): Int = when (status) {
        // Android's public THERMAL_STATUS_* values: 0 none, 1 light,
        // 2 moderate, 3 severe, 4 critical, 5 emergency, 6 shutdown.
        PowerManager.THERMAL_STATUS_NONE, PowerManager.THERMAL_STATUS_LIGHT -> 0
        PowerManager.THERMAL_STATUS_MODERATE -> 1
        PowerManager.THERMAL_STATUS_SEVERE -> 2
        else -> if (status >= PowerManager.THERMAL_STATUS_CRITICAL) 3 else 0
    }

    fun readThermalLevel(context: Context): Int {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.Q) return 0
        return runCatching {
            val pm = context.getSystemService(Context.POWER_SERVICE) as? PowerManager ?: return 0
            thermalLevel(pm.currentThermalStatus)
        }.getOrDefault(0)
    }

    /** Observe the device's actual thermal state, not just a cold-start sample.
     * Existing native adaptation policy remains responsible for quality choices. */
    fun observeThermalLevel(context: Context, report: (Int) -> Unit): AutoCloseable? {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.Q) { report(0); return null }
        return runCatching { observeThermalLevelQ(context, report) }.getOrElse {
            report(readThermalLevel(context)); null
        }
    }

    @androidx.annotation.RequiresApi(Build.VERSION_CODES.Q)
    private fun observeThermalLevelQ(context: Context, report: (Int) -> Unit): AutoCloseable {
        val pm = context.getSystemService(Context.POWER_SERVICE) as PowerManager
        val owner = LifecycleCallbackFence()
        val listener = PowerManager.OnThermalStatusChangedListener { status ->
            owner.emit { report(thermalLevel(status)) }
        }
        pm.addThermalStatusListener(context.mainExecutor, listener)
        try {
            listener.onThermalStatusChanged(pm.currentThermalStatus)
        } catch (failure: Exception) {
            owner.retire()
            runCatching { pm.removeThermalStatusListener(listener) }
            throw failure
        }
        return AutoCloseable {
            owner.retire()
            runCatching { pm.removeThermalStatusListener(listener) }
        }
    }

    @Suppress("DEPRECATION")
    private fun readDisplayBounds(context: Context): Triple<Int, Int, Int> {
        return runCatching {
            val wm = context.getSystemService(Context.WINDOW_SERVICE) as? WindowManager
            val display = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                runCatching { context.display }.getOrNull()
                    ?: (context.getSystemService(Context.DISPLAY_SERVICE) as? DisplayManager)
                        ?.getDisplay(Display.DEFAULT_DISPLAY)
                    ?: wm?.defaultDisplay
            } else {
                (context.getSystemService(Context.DISPLAY_SERVICE) as? DisplayManager)
                    ?.getDisplay(Display.DEFAULT_DISPLAY)
                    ?: wm?.defaultDisplay
            }
            val currentFps = display?.refreshRate?.roundToInt() ?: 60
            val modeMaxFps = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.M) {
                val currentMode = display?.mode
                val modes = display?.supportedModes
                val sameResMax = if (currentMode != null && modes != null) {
                    modes.filter {
                        it.physicalWidth == currentMode.physicalWidth &&
                            it.physicalHeight == currentMode.physicalHeight
                    }.maxOfOrNull { it.refreshRate.roundToInt() }
                } else {
                    null
                }
                sameResMax ?: modes?.maxOfOrNull { it.refreshRate.roundToInt() } ?: currentFps
            } else {
                currentFps
            }
            val fps = maxOf(currentFps, modeMaxFps)
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R && wm != null) {
                val bounds = wm.currentWindowMetrics.bounds
                Triple(bounds.width(), bounds.height(), fps)
            } else {
                val dm = DisplayMetrics()
                wm?.defaultDisplay?.getRealMetrics(dm)
                Triple(dm.widthPixels, dm.heightPixels, fps)
            }
        }.getOrDefault(Triple(2560, 1440, 60))
    }
}
