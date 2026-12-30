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
            maxFps = maxFps.coerceIn(60, 165),
            hwHevcDecoderName = hwHevcName,
        )
    }

    data class AdaptivePlaybackCaps(
        val supported: Boolean,
        val maxWidth: Int,
        val maxHeight: Int,
    )

    fun probeAdaptivePlayback(mime: String, codecName: String? = null): AdaptivePlaybackCaps {
        return runCatching {
            val infos = MediaCodecList(MediaCodecList.REGULAR_CODECS).codecInfos
            val match = infos.firstOrNull { info ->
                if (info.isEncoder) return@firstOrNull false
                if (codecName != null) {
                    info.name.equals(codecName, ignoreCase = true)
                } else {
                    val name = info.name
                    val isKnownSw = name.startsWith("c2.android.", ignoreCase = true) ||
                        name.startsWith("OMX.google.", ignoreCase = true) ||
                        name.contains(".sw.", ignoreCase = true) ||
                        name.endsWith(".secure", ignoreCase = true) ||
                        name.contains(".secure.", ignoreCase = true)
                    !isKnownSw && info.supportedTypes.any { it.equals(mime, ignoreCase = true) }
                }
            } ?: return AdaptivePlaybackCaps(supported = false, maxWidth = 0, maxHeight = 0)
            val caps = match.getCapabilitiesForType(mime)
                ?: return AdaptivePlaybackCaps(supported = false, maxWidth = 0, maxHeight = 0)
            val adaptive = caps.isFeatureSupported(MediaCodecInfo.CodecCapabilities.FEATURE_AdaptivePlayback)
            val vc = caps.videoCapabilities
            val maxW = vc?.supportedWidths?.upper ?: 3840
            val maxH = vc?.supportedHeights?.upper ?: 2160
            AdaptivePlaybackCaps(supported = adaptive, maxWidth = maxW, maxHeight = maxH)
        }.getOrDefault(AdaptivePlaybackCaps(supported = false, maxWidth = 0, maxHeight = 0))
    }

    fun supportsHardware4kDecode(
        hwHevcName: String? = findHardwareHevcDecoderName(),
        cachedInfos: Array<MediaCodecInfo>? = null,
    ): Boolean {
        return runCatching {
            val infos = cachedInfos ?: MediaCodecList(MediaCodecList.REGULAR_CODECS).codecInfos
            val targetMime = if (hwHevcName != null) MediaFormat.MIMETYPE_VIDEO_HEVC else MediaFormat.MIMETYPE_VIDEO_AVC
            infos.any { info ->
                if (info.isEncoder) return@any false
                if (hwHevcName != null && !info.name.equals(hwHevcName, ignoreCase = true)) return@any false
                val name = info.name
                val isKnownSw = name.startsWith("c2.android.", ignoreCase = true) ||
                    name.startsWith("OMX.google.", ignoreCase = true) ||
                    name.contains(".sw.", ignoreCase = true) ||
                    name.endsWith(".secure", ignoreCase = true) ||
                    name.contains(".secure.", ignoreCase = true)
                if (isKnownSw) return@any false
                if (!info.supportedTypes.any { it.equals(targetMime, ignoreCase = true) }) return@any false
                val vc = info.getCapabilitiesForType(targetMime)?.videoCapabilities ?: return@any false
                vc.isSizeSupported(3840, 2160)
            }
        }.getOrDefault(false)
    }

    fun findHardwareHevcDecoderName(cachedInfos: Array<MediaCodecInfo>? = null): String? {
        return runCatching {
            val infos = cachedInfos ?: MediaCodecList(MediaCodecList.REGULAR_CODECS).codecInfos
            infos.firstOrNull { info ->
                if (info.isEncoder) return@firstOrNull false
                val supportsHevc = info.supportedTypes.any {
                    it.equals(MediaFormat.MIMETYPE_VIDEO_HEVC, ignoreCase = true)
                }
                if (!supportsHevc) return@firstOrNull false
                val name = info.name
                val isKnownSw = name.startsWith("c2.android.", ignoreCase = true) ||
                    name.startsWith("OMX.google.", ignoreCase = true) ||
                    name.contains(".sw.", ignoreCase = true) ||
                    name.endsWith(".secure", ignoreCase = true) ||
                    name.contains(".secure.", ignoreCase = true)
                if (isKnownSw) return@firstOrNull false
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                    info.isHardwareAccelerated && !info.isSoftwareOnly
                } else {
                    true
                }
            }?.name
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
