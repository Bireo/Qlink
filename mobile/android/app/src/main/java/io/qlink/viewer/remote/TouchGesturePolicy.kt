package io.qlink.viewer.remote

import kotlin.math.abs
import kotlin.math.hypot

/** Distances are in view pixels. A second tap must reuse the first desktop pixel. */
internal fun matchesSecondTap(elapsedMs: Long, distancePx: Float, radiusPx: Float) =
    elapsedMs in 0L..360L && distancePx <= radiusPx

internal fun sameViewportAspect(w: Int, h: Int, oldW: Int, oldH: Int): Boolean =
    abs((w.toDouble() * oldH) / (h.toDouble() * oldW) - 1.0) <= 0.03

/** Accumulate the span until ownership is clear, then consume only incremental changes. */
internal class PinchAccumulator {
    var span = 1f
        private set
    var active = false
        private set

    fun update(delta: Float, scrolling: Boolean = false): Float? {
        if (!delta.isFinite() || delta <= 0f) return null
        if (active) return delta
        span *= delta
        if (abs(span - 1f) < (if (scrolling) 0.09f else 0.05f)) return null
        active = true
        return span
    }
}

/** Retain sub-threshold motion so a slow pinch still travels. Rebase at either stop. */
internal class StablePinchScale(initial: Float) {
    private var raw = initial
    private var displayed = initial

    fun update(factor: Float): Float {
        if (!factor.isFinite() || factor <= 0f) return displayed
        raw = (raw * factor).coerceIn(1f, 5f)
        if (raw == 1f || raw == 5f || abs(raw - displayed) >= displayed * 0.003f) {
            displayed = raw
        }
        return displayed
    }
}

internal class PinchTranslation(private val threshold: Float) {
    private var residual = 0f

    fun update(step: Float): Float {
        if (!step.isFinite()) return 0f
        residual += step
        if (abs(residual) < threshold) return 0f
        val result = residual
        residual = 0f
        return result
    }
}

/** One host edge even when two widgets share a modifier or camera button. */
internal class HeldInputs {
    private val counts = mutableMapOf<Int, Int>()
    val active get() = counts.isNotEmpty()
    var sequence = 0L
        private set

    fun change(code: Int, down: Boolean): Boolean {
        val before = counts[code] ?: 0
        if (!down && before == 0) return false
        if (down) sequence++
        val after = if (down) before + 1 else before - 1
        if (after == 0) counts.remove(code) else counts[code] = after
        return before == 0 || after == 0
    }

    fun clear() {
        counts.clear()
        sequence++
    }
}

/** Inverse of the fitted video layer's centered scale and screen-space translation. */
internal fun cameraTapAxis(point: Float, extent: Float, image: Float, zoom: Float, pan: Float): Float? {
    if (extent <= 0f || image <= 0f || zoom < 1f || point !in 0f..extent) return null
    val normalized = 0.5f + (point - extent / 2f - pan) / (image * zoom)
    return normalized.takeIf { it in 0f..1f }
}

/** Positive occlusion and image sizes are already in stage pixels. */
internal fun keyboardShift(
    stage: Float, image: Float, pan: Float, anchor: Float, covered: Float,
    margin: Float, manualShift: Float? = null,
): Float {
    if (stage <= 0f || image <= 0f || covered <= 0f) return 0f
    val visible = (stage - covered).coerceAtLeast(0f)
    val center = stage * 0.5f + pan
    val bottomSlack = (center + image * 0.5f - visible).coerceAtLeast(0f)
    val point = center + (anchor - 0.5f) * image
    val shift = manualShift ?: ((visible - margin).coerceAtLeast(0f) - point)
    return shift.coerceIn(-bottomSlack, 0f)
}

internal enum class ThreeFingerOutcome {
    NONE,
    QUICK_TAP,
    HOLD_FIRE,
}

/**
 * Pure-Kotlin state machine disambiguating:
 * - 3-finger quick tap (all 3 down & lifted within [tapMaxDurationMs] and <= [tapSlopPx]) -> toggle virtual mouse
 * - 3-finger press-and-hold (all 3 steady for >= [holdDurationMs] and <= [holdSlopPx]) -> right-click once, suppressing tap on lift
 * - 3-finger swipe/pinch/4-finger/late-3rd-finger -> rejected cleanly with zero misfires.
 */
internal class ThreeFingerGestureTracker(
    private val holdSlopPx: Float,
    private val tapSlopPx: Float,
    val holdDurationMs: Long = 400L,
    val tapMaxDurationMs: Long = 260L,
    val syncWindowMs: Long = 160L,
) {
    private val startX = mutableMapOf<Long, Float>()
    private val startY = mutableMapOf<Long, Float>()

    var firstDownMs: Long = -1L
        private set
    var threeFingerStartMs: Long = -1L
        private set
    var maxPointerCount: Int = 0
        private set
    var holdFired: Boolean = false
        private set
    private var holdDisarmed: Boolean = false
    var contaminated: Boolean = false
        private set
    var maxDisplacementPx: Float = 0f
        private set

    val isArmedForHold: Boolean
        get() = !contaminated && !holdFired && !holdDisarmed && threeFingerStartMs >= 0L && maxPointerCount == 3

    fun onFirstDown(pointerId: Long, x: Float, y: Float, timeMs: Long) {
        startX.clear()
        startY.clear()
        startX[pointerId] = x
        startY[pointerId] = y
        firstDownMs = timeMs
        threeFingerStartMs = -1L
        maxPointerCount = 1
        holdFired = false
        holdDisarmed = false
        contaminated = false
        maxDisplacementPx = 0f
    }

    fun invalidate() {
        contaminated = true
    }

    fun onActivePointers(
        ids: LongArray,
        xs: FloatArray,
        ys: FloatArray,
        timeMs: Long,
    ): ThreeFingerOutcome {
        val count = ids.size
        if (count > maxPointerCount) {
            maxPointerCount = count
        }
        if (count > 3) {
            contaminated = true
            return ThreeFingerOutcome.NONE
        }
        for (i in 0 until count) {
            val id = ids[i]
            val sx = startX[id]
            val sy = startY[id]
            if (sx == null || sy == null) {
                startX[id] = xs[i]
                startY[id] = ys[i]
            } else {
                val disp = hypot((xs[i] - sx).toDouble(), (ys[i] - sy).toDouble()).toFloat()
                if (disp > maxDisplacementPx) maxDisplacementPx = disp
            }
        }
        if (startX.size > 3) {
            contaminated = true
            return ThreeFingerOutcome.NONE
        }
        if (threeFingerStartMs >= 0L && count < 3) {
            holdDisarmed = true
        }
        if (maxDisplacementPx > holdSlopPx) {
            contaminated = true
            return ThreeFingerOutcome.NONE
        }
        if (count == 3 && threeFingerStartMs < 0L) {
            if (firstDownMs >= 0L && (timeMs - firstDownMs) in 0L..syncWindowMs) {
                threeFingerStartMs = timeMs
            } else {
                contaminated = true
            }
        }
        return checkHoldTimer(activeCount = count, nowMs = timeMs)
    }

    fun checkHoldTimer(activeCount: Int, nowMs: Long): ThreeFingerOutcome {
        if (!isArmedForHold || activeCount != 3) return ThreeFingerOutcome.NONE
        if (maxDisplacementPx > holdSlopPx) {
            contaminated = true
            return ThreeFingerOutcome.NONE
        }
        if (nowMs - threeFingerStartMs >= holdDurationMs) {
            holdFired = true
            return ThreeFingerOutcome.HOLD_FIRE
        }
        return ThreeFingerOutcome.NONE
    }

    fun onAllUp(timeMs: Long, cancelled: Boolean = false): ThreeFingerOutcome {
        if (cancelled || contaminated || holdFired) return ThreeFingerOutcome.NONE
        if (maxPointerCount != 3 || threeFingerStartMs < 0L || firstDownMs < 0L) return ThreeFingerOutcome.NONE
        val totalDur = timeMs - firstDownMs
        if (totalDur !in 0L..tapMaxDurationMs) return ThreeFingerOutcome.NONE
        if (maxDisplacementPx > tapSlopPx) return ThreeFingerOutcome.NONE
        return ThreeFingerOutcome.QUICK_TAP
    }
}

internal enum class HudStreamState {
    ACTIVE,
    STATIC_IDLE,
    UNKNOWN,
    RECOVERING,
}

/**
 * Distinguishes a healthy static Windows desktop (0 new DXGI frames while telemetry heartbeat & RTT stay alive)
 * from a true stalled/recovering link so HUD never flashes false "恢复中" or wipes RTT.
 */
internal fun evaluateHudStreamState(
    isConnected: Boolean,
    displayFps: Float?,
    rttMs: Float,
    lossPct: Float,
    fecUnrecFrames: Int,
    lastVideoFrameAtMs: Long,
    lastTelemetryAtMs: Long,
    nowMs: Long,
    sourceStaticConfirmed: Boolean = false,
): HudStreamState {
    if (!isConnected) return HudStreamState.RECOVERING
    val telemetryAgeMs = if (lastTelemetryAtMs > 0L) (nowMs - lastTelemetryAtMs).coerceAtLeast(0L) else Long.MAX_VALUE
    if (lastTelemetryAtMs > 0L && telemetryAgeMs > 3_000L) {
        return HudStreamState.RECOVERING
    }
    val linkHeartbeatAlive = lastTelemetryAtMs > 0L && telemetryAgeMs <= 3_000L && rttMs > 0f
    val frameAgeMs = if (lastVideoFrameAtMs > 0L) (nowMs - lastVideoFrameAtMs).coerceAtLeast(0L) else Long.MAX_VALUE
    if (displayFps == null) return HudStreamState.UNKNOWN
    if (displayFps < 0.5f) {
        // Fresh incoming video with no displayed frames is not a static desktop.
        if (frameAgeMs < 1500L || lastVideoFrameAtMs == 0L) return HudStreamState.RECOVERING
        val linkHealthy = linkHeartbeatAlive && fecUnrecFrames <= 0 && lossPct < 2.0f
        if (linkHealthy && sourceStaticConfirmed) return HudStreamState.STATIC_IDLE
        if (!linkHealthy && frameAgeMs > 2_000L) return HudStreamState.RECOVERING
        // A quiet transport says nothing about whether the host's desktop changed.
        return HudStreamState.UNKNOWN
    }
    return HudStreamState.ACTIVE
}
