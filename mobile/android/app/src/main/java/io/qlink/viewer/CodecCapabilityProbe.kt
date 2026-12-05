package io.qlink.viewer

import android.content.Context
import android.media.MediaCodecList
import android.media.MediaFormat
import android.os.Build
import android.os.PowerManager
import android.util.DisplayMetrics
import android.view.WindowManager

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
        val hwHevcName = findHardwareHevcDecoderName()
        val mask = if (hwHevcName != null) {
            CODEC_MASK_H264 or CODEC_MASK_HEVC
        } else {
            CODEC_MASK_H264
        }

        val (physW, physH, maxFps) = readDisplayBounds(context)
        // Ensure landscape orientation (long edge x short edge) for remote desktop stream caps
        val longEdge = maxOf(physW, physH).coerceIn(1280, 3840)
        val shortEdge = minOf(physW, physH).coerceIn(720, 2160)
        return ProbedVideoCaps(
            codecMask = mask,
            maxWidth = longEdge,
            maxHeight = shortEdge,
            maxFps = maxFps.coerceIn(60, 120),
            hwHevcDecoderName = hwHevcName,
        )
    }

    fun findHardwareHevcDecoderName(): String? {
        return runCatching {
            val infos = MediaCodecList(MediaCodecList.REGULAR_CODECS).codecInfos
            infos.firstOrNull { info ->
                if (info.isEncoder) return@firstOrNull false
                val supportsHevc = info.supportedTypes.any {
                    it.equals(MediaFormat.MIMETYPE_VIDEO_HEVC, ignoreCase = true)
                }
                if (!supportsHevc) return@firstOrNull false
                val name = info.name
                val isKnownSw = name.startsWith("c2.android.", ignoreCase = true) ||
                    name.startsWith("OMX.google.", ignoreCase = true) ||
                    name.contains(".sw.", ignoreCase = true)
                if (isKnownSw) return@firstOrNull false
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                    info.isHardwareAccelerated && !info.isSoftwareOnly
                } else {
                    true
                }
            }?.name
        }.getOrNull()
    }

    fun readThermalLevel(context: Context): Int {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.Q) return 0
        return runCatching {
            val pm = context.getSystemService(Context.POWER_SERVICE) as? PowerManager ?: return 0
            when (pm.currentThermalStatus) {
                PowerManager.THERMAL_STATUS_NONE,
                PowerManager.THERMAL_STATUS_LIGHT -> 0
                PowerManager.THERMAL_STATUS_MODERATE -> 1
                PowerManager.THERMAL_STATUS_SEVERE -> 2
                else -> 3 // CRITICAL / EMERGENCY / SHUTDOWN
            }
        }.getOrDefault(0)
    }

    @Suppress("DEPRECATION")
    private fun readDisplayBounds(context: Context): Triple<Int, Int, Int> {
        return runCatching {
            val wm = context.getSystemService(Context.WINDOW_SERVICE) as? WindowManager
            val fps = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                context.display?.refreshRate?.toInt() ?: 60
            } else {
                wm?.defaultDisplay?.refreshRate?.toInt() ?: 60
            }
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
