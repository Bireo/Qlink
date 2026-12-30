package io.qlink.viewer

import io.qlink.viewer.remote.ExtendedTelemetry
import io.qlink.viewer.remote.HeldInputs
import io.qlink.viewer.remote.HudStreamState
import io.qlink.viewer.remote.PinchAccumulator
import io.qlink.viewer.remote.PinchTranslation
import io.qlink.viewer.remote.RemoteDisplayItem
import io.qlink.viewer.remote.StablePinchScale
import io.qlink.viewer.remote.ThreeFingerGestureTracker
import io.qlink.viewer.remote.ThreeFingerOutcome
import io.qlink.viewer.remote.cameraTapAxis
import io.qlink.viewer.remote.evaluateHudStreamState
import io.qlink.viewer.remote.keyboardShift
import io.qlink.viewer.remote.matchesSecondTap
import io.qlink.viewer.remote.resolveActiveResolutionSpec
import io.qlink.viewer.remote.resolveNextDisplayItem
import io.qlink.viewer.remote.sameViewportAspect
import org.junit.Assert.*
import org.junit.Test

class TouchGesturePolicyTest {
    @Test fun slowPinchPreservesMotionBeforeRecognition() {
        val pinch = PinchAccumulator()
        repeat(4) { assertNull(pinch.update(1.01f)) }
        assertEquals(1.05101f, pinch.update(1.01f)!!, 0.0001f)
        assertEquals(0.99f, pinch.update(0.99f)!!, 0f)
    }

    @Test fun pinchCanTakeOverPanWithoutZoomingOnJitter() {
        val pinch = PinchAccumulator()
        assertNull(pinch.update(Float.NaN))
        assertNull(pinch.update(0.94f, scrolling = true))
        assertTrue(pinch.update(0.94f, scrolling = true)!! < 0.91f)
        assertTrue(pinch.active)
    }

    @Test fun doubleTapRequiresBothTimeAndProximity() {
        assertTrue(matchesSecondTap(320, 18f, 20f))
        assertFalse(matchesSecondTap(361, 2f, 20f))
        assertFalse(matchesSecondTap(100, 21f, 20f))
        assertFalse(matchesSecondTap(-1, 0f, 20f))
    }

    @Test fun bitrateDrivenResizePreservesViewportButRotationResetsIt() {
        assertTrue(sameViewportAspect(1280, 720, 1920, 1080))
        assertTrue(sameViewportAspect(1920, 1088, 1920, 1080))
        assertFalse(sameViewportAspect(1080, 1920, 1920, 1080))
    }

    @Test fun stationaryNoiseDoesNotPumpZoomOrDiscardSlowMotion() {
        val scale = StablePinchScale(2f)
        repeat(120) {
            assertEquals(2f, scale.update(1.002f), 0f)
            assertEquals(2f, scale.update(1f / 1.002f), 0f)
        }
        repeat(8) { scale.update(1.001f) }
        assertTrue(scale.update(1f) > 2.01f)
    }

    @Test fun reverseImmediatelyAfterHittingEitherZoomLimit() {
        val scale = StablePinchScale(3f)
        assertEquals(5f, scale.update(4f), 0f)
        assertEquals(4.5f, scale.update(.9f), .001f)
        assertEquals(1f, scale.update(.1f), 0f)
        assertEquals(1.1f, scale.update(1.1f), .001f)
        assertEquals(1.1f, scale.update(Float.NaN), .001f)
    }

    @Test fun suppressCentroidTremorWhilePreservingDeliberateTranslation() {
        val pan = PinchTranslation(1f)
        repeat(120) {
            assertEquals(0f, pan.update(.4f), 0f)
            assertEquals(0f, pan.update(-.4f), 0f)
        }
        assertEquals(0f, pan.update(Float.NaN), 0f)
        repeat(3) { assertEquals(0f, pan.update(.25f), 0f) }
        assertEquals(1f, pan.update(.25f), 0f)
        assertEquals(-4f, pan.update(-4f), 0f)
    }

    @Test fun overlappingWidgetsReleaseSharedModifierOnlyOnce() {
        val keys = HeldInputs()
        assertTrue(keys.change(17, true))
        assertFalse(keys.change(17, true))
        assertTrue(keys.change(65, true))
        assertFalse(keys.change(17, false))
        assertTrue(keys.change(65, false))
        assertTrue(keys.active)
        assertTrue(keys.change(17, false))
        assertFalse(keys.change(17, false))
        assertFalse(keys.active)
    }

    @Test fun mousePressBetweenCanvasEventsStillConsumesTheTap() {
        val buttons = HeldInputs()
        val atDown = buttons.sequence
        assertTrue(buttons.change(2, true))
        assertTrue(buttons.change(2, false))
        assertFalse(buttons.active)
        assertNotEquals(atDown, buttons.sequence)
        buttons.change(1, true)
        buttons.clear()
        assertFalse(buttons.change(1, false))
        assertFalse(buttons.active)
    }

    @Test fun cameraTapRejectsBarsAndStageInsets() {
        assertNull(cameraTapAxis(10f, 800f, 600f, 1f, 0f))
        assertNull(cameraTapAxis(-1f, 800f, 800f, 2f, 0f))
        assertEquals(0f, cameraTapAxis(100f, 800f, 600f, 1f, 0f)!!, 0f)
    }

    @Test fun cameraTapInvertsScaledPannedFrame() {
        for (zoom in listOf(1f, 1.5f, 3f, 5f)) {
            for (pan in listOf(-82f, 0f, 47f)) {
                for (pixel in 0..100) {
                    val coord = pixel / 100f
                    val point = 400f + (coord - .5f) * 600f * zoom + pan
                    if (point in 0f..800f) assertEquals(coord, cameraTapAxis(point, 800f, 600f, zoom, pan)!!, .00001f)
                }
            }
        }
    }

    @Test fun keyboardDoesNotExposeBlackBarUnderBottomRow() {
        assertEquals(-180f, keyboardShift(800f, 560f, 0f, 1f, 300f, 36f), 0f)
        assertEquals(0f, keyboardShift(800f, 560f, 0f, .25f, 300f, 36f), 0f)
        assertEquals(0f, keyboardShift(800f, 560f, 0f, 1f, 0f, 36f, -150f), 0f)
    }

    @Test fun manualPanSurvivesZoomAndCursorChangesButRemainsBounded() {
        for (anchor in listOf(0f, .5f, 1f)) {
            assertEquals(-120f, keyboardShift(800f, 1600f, 20f, anchor, 300f, 36f, -120f), 0f)
            assertEquals(-30f, keyboardShift(800f, 560f, 0f, anchor, 150f, 36f, -120f), 0f)
        }
    }

    @Test fun threeFingerQuickTapTriggersVirtualMouseWithStaggeredContacts() {
        val tracker = ThreeFingerGestureTracker(holdSlopPx = 18f, tapSlopPx = 16f)
        tracker.onFirstDown(1L, 100f, 200f, timeMs = 1000L)
        assertEquals(
            ThreeFingerOutcome.NONE,
            tracker.onActivePointers(
                longArrayOf(1L, 2L),
                floatArrayOf(102f, 200f),
                floatArrayOf(201f, 210f),
                timeMs = 1030L,
            ),
        )
        assertEquals(
            ThreeFingerOutcome.NONE,
            tracker.onActivePointers(
                longArrayOf(1L, 2L, 3L),
                floatArrayOf(104f, 202f, 300f),
                floatArrayOf(202f, 212f, 205f),
                timeMs = 1060L,
            ),
        )
        assertTrue(tracker.isArmedForHold)
        // Staggered lift: 3 -> 2 -> 1 -> 0 within tapMaxDurationMs (260ms)
        assertEquals(
            ThreeFingerOutcome.NONE,
            tracker.onActivePointers(
                longArrayOf(1L, 2L),
                floatArrayOf(105f, 204f),
                floatArrayOf(203f, 214f),
                timeMs = 1140L,
            ),
        )
        assertFalse(tracker.isArmedForHold)
        assertEquals(
            ThreeFingerOutcome.NONE,
            tracker.onActivePointers(
                longArrayOf(1L),
                floatArrayOf(106f),
                floatArrayOf(204f),
                timeMs = 1160L,
            ),
        )
        assertEquals(ThreeFingerOutcome.QUICK_TAP, tracker.onAllUp(timeMs = 1180L))
    }

    @Test fun threeFingerHoldFiresRightClickAndSuppressesTapOnRelease() {
        val tracker = ThreeFingerGestureTracker(holdSlopPx = 18f, tapSlopPx = 16f, holdDurationMs = 400L)
        tracker.onFirstDown(1L, 100f, 100f, timeMs = 500L)
        assertEquals(
            ThreeFingerOutcome.NONE,
            tracker.onActivePointers(
                longArrayOf(1L, 2L, 3L),
                floatArrayOf(100f, 180f, 260f),
                floatArrayOf(100f, 105f, 102f),
                timeMs = 540L,
            ),
        )
        // Just before threshold -> NONE
        assertEquals(ThreeFingerOutcome.NONE, tracker.checkHoldTimer(activeCount = 3, nowMs = 939L))
        assertFalse(tracker.holdFired)
        // At threshold (540 + 400 = 940ms) -> HOLD_FIRE once
        assertEquals(ThreeFingerOutcome.HOLD_FIRE, tracker.checkHoldTimer(activeCount = 3, nowMs = 940L))
        assertTrue(tracker.holdFired)
        // Subsequent checks must not double-fire
        assertEquals(ThreeFingerOutcome.NONE, tracker.checkHoldTimer(activeCount = 3, nowMs = 1100L))
        // Lifting must suppress QUICK_TAP
        assertEquals(ThreeFingerOutcome.NONE, tracker.onAllUp(timeMs = 1200L))
    }

    @Test fun threeFingerMovementOverSlopCancelsBothHoldAndTap() {
        val tracker = ThreeFingerGestureTracker(holdSlopPx = 18f, tapSlopPx = 16f)
        tracker.onFirstDown(1L, 100f, 100f, timeMs = 100L)
        tracker.onActivePointers(
            longArrayOf(1L, 2L, 3L),
            floatArrayOf(100f, 200f, 300f),
            floatArrayOf(100f, 100f, 100f),
            timeMs = 130L,
        )
        // Move finger 2 by 25px (> 18px holdSlopPx)
        assertEquals(
            ThreeFingerOutcome.NONE,
            tracker.onActivePointers(
                longArrayOf(1L, 2L, 3L),
                floatArrayOf(100f, 225f, 300f),
                floatArrayOf(100f, 100f, 100f),
                timeMs = 180L,
            ),
        )
        assertTrue(tracker.contaminated)
        assertFalse(tracker.isArmedForHold)
        assertEquals(ThreeFingerOutcome.NONE, tracker.checkHoldTimer(activeCount = 3, nowMs = 700L))
        assertEquals(ThreeFingerOutcome.NONE, tracker.onAllUp(timeMs = 200L))
    }

    @Test fun twoFingerAndFourFingerAndLateThirdNeverMisfire() {
        // 2-finger tap -> NONE
        val two = ThreeFingerGestureTracker(holdSlopPx = 18f, tapSlopPx = 16f)
        two.onFirstDown(1L, 100f, 100f, timeMs = 100L)
        assertEquals(
            ThreeFingerOutcome.NONE,
            two.onActivePointers(longArrayOf(1L, 2L), floatArrayOf(100f, 180f), floatArrayOf(100f, 100f), timeMs = 120L),
        )
        assertEquals(ThreeFingerOutcome.NONE, two.checkHoldTimer(activeCount = 2, nowMs = 700L))
        assertEquals(ThreeFingerOutcome.NONE, two.onAllUp(timeMs = 180L))

        // 4-finger touch -> contaminates immediately, NONE on hold and release
        val four = ThreeFingerGestureTracker(holdSlopPx = 18f, tapSlopPx = 16f)
        four.onFirstDown(1L, 100f, 100f, timeMs = 100L)
        four.onActivePointers(
            longArrayOf(1L, 2L, 3L),
            floatArrayOf(100f, 160f, 220f),
            floatArrayOf(100f, 100f, 100f),
            timeMs = 120L,
        )
        four.onActivePointers(
            longArrayOf(1L, 2L, 3L, 4L),
            floatArrayOf(100f, 160f, 220f, 280f),
            floatArrayOf(100f, 100f, 100f, 100f),
            timeMs = 140L,
        )
        assertTrue(four.contaminated)
        assertEquals(ThreeFingerOutcome.NONE, four.checkHoldTimer(activeCount = 3, nowMs = 700L))
        assertEquals(ThreeFingerOutcome.NONE, four.onAllUp(timeMs = 180L))

        // Late 3rd finger (> 160ms syncWindowMs) -> contaminates
        val late = ThreeFingerGestureTracker(holdSlopPx = 18f, tapSlopPx = 16f)
        late.onFirstDown(1L, 100f, 100f, timeMs = 100L)
        late.onActivePointers(
            longArrayOf(1L, 2L, 3L),
            floatArrayOf(100f, 160f, 220f),
            floatArrayOf(100f, 100f, 100f),
            timeMs = 300L,
        )
        assertTrue(late.contaminated)
        assertEquals(ThreeFingerOutcome.NONE, late.checkHoldTimer(activeCount = 3, nowMs = 900L))
        assertEquals(ThreeFingerOutcome.NONE, late.onAllUp(timeMs = 320L))

        // Lifting 1 of 3 fingers then landing a 4th distinct pointer must disarm hold and contaminate
        val reland = ThreeFingerGestureTracker(holdSlopPx = 18f, tapSlopPx = 16f)
        reland.onFirstDown(1L, 100f, 100f, timeMs = 100L)
        reland.onActivePointers(
            longArrayOf(1L, 2L, 3L),
            floatArrayOf(100f, 160f, 220f),
            floatArrayOf(100f, 100f, 100f),
            timeMs = 130L,
        )
        reland.onActivePointers(longArrayOf(1L, 2L), floatArrayOf(100f, 160f), floatArrayOf(100f, 100f), timeMs = 200L)
        assertFalse(reland.isArmedForHold)
        reland.onActivePointers(
            longArrayOf(1L, 2L, 4L),
            floatArrayOf(100f, 160f, 220f),
            floatArrayOf(100f, 100f, 100f),
            timeMs = 600L,
        )
        assertTrue(reland.contaminated)
        assertEquals(ThreeFingerOutcome.NONE, reland.checkHoldTimer(activeCount = 3, nowMs = 1000L))
        assertEquals(ThreeFingerOutcome.NONE, reland.onAllUp(timeMs = 620L))
    }

    @Test fun extendedTelemetry_prefersRenderedThenSubmittedThenTransportFpsAndAdditiveLatency() {
        val withRendered = ExtendedTelemetry(
            fps = 60f,
            submittedFps = 58f,
            renderedFps = 55f,
            capP50Ms = 1.5f,
            encP50Ms = 3.0f,
            netFecP50Ms = 12.0f,
            decP50Ms = 4.5f,
            presentP50Ms = 2.0f,
            frameDelayMs = 0f,
        )
        assertEquals(55f, withRendered.displayFps ?: -1f, 0.001f)
        assertTrue(withRendered.hasLatencyBreakdown)
        assertEquals(23.0f, withRendered.additiveLatencyTotalMs, 0.001f)
        assertEquals(23.0f, withRendered.effectiveFrameDelayMs, 0.001f)

        val submittedOnly = withRendered.copy(renderedFps = null, frameDelayMs = 24.2f)
        assertEquals(null, submittedOnly.displayFps)
        assertEquals(24.2f, submittedOnly.effectiveFrameDelayMs, 0.001f)

        val transportOnly = withRendered.copy(renderedFps = 0f, submittedFps = 0f, fps = 45f)
        assertEquals(0f, transportOnly.displayFps ?: -1f, 0.001f)
    }

    @Test fun quietTransportOrMissingPresentationCannotBeLabeledStatic() {
        fun state(fps: Float?, age: Long, static: Boolean = false) =
            evaluateHudStreamState(true, fps, 10f, 0f, 0, 10000L - age, 9900L, 10000L, static)
        assertEquals(HudStreamState.UNKNOWN, state(null, 6000L))
        assertEquals(HudStreamState.UNKNOWN, state(0f, 6000L))
        assertEquals(HudStreamState.RECOVERING, state(0f, 16L, true))
        assertEquals(HudStreamState.ACTIVE, state(19f, 16L))
    }

    @Test fun hudStreamState_distinguishesHealthyStaticDesktopFromTrueRecovery() {
        val now = 20_000L
        // Healthy static desktop: 0 fps & 6s since last frame, but telemetry heartbeat & RTT are alive with 0 unrec/loss
        assertEquals(
            HudStreamState.STATIC_IDLE,
            evaluateHudStreamState(
                isConnected = true,
                displayFps = 0f,
                rttMs = 18f,
                lossPct = 0.0f,
                fecUnrecFrames = 0,
                lastVideoFrameAtMs = now - 6_000L,
                lastTelemetryAtMs = now - 400L,
                nowMs = now,
                sourceStaticConfirmed = true,
            ),
        )
        // Active stream
        assertEquals(
            HudStreamState.ACTIVE,
            evaluateHudStreamState(
                isConnected = true,
                displayFps = 59.5f,
                rttMs = 18f,
                lossPct = 0.0f,
                fecUnrecFrames = 0,
                lastVideoFrameAtMs = now - 20L,
                lastTelemetryAtMs = now - 200L,
                nowMs = now,
            ),
        )
        // Stale telemetry (>3s) -> RECOVERING even if displayFps > 0
        assertEquals(
            HudStreamState.RECOVERING,
            evaluateHudStreamState(
                isConnected = true,
                displayFps = 30f,
                rttMs = 18f,
                lossPct = 0f,
                fecUnrecFrames = 0,
                lastVideoFrameAtMs = now - 4_000L,
                lastTelemetryAtMs = now - 3_500L,
                nowMs = now,
            ),
        )
        // 0 fps >2s with FEC unrecoverable frames -> RECOVERING
        assertEquals(
            HudStreamState.RECOVERING,
            evaluateHudStreamState(
                isConnected = true,
                displayFps = 0f,
                rttMs = 45f,
                lossPct = 0.5f,
                fecUnrecFrames = 2,
                lastVideoFrameAtMs = now - 2_500L,
                lastTelemetryAtMs = now - 300L,
                nowMs = now,
            ),
        )
        // 0 fps >2s with high loss -> RECOVERING
        assertEquals(
            HudStreamState.RECOVERING,
            evaluateHudStreamState(
                isConnected = true,
                displayFps = 0f,
                rttMs = 45f,
                lossPct = 4.0f,
                fecUnrecFrames = 0,
                lastVideoFrameAtMs = now - 2_500L,
                lastTelemetryAtMs = now - 300L,
                nowMs = now,
            ),
        )
        // Disconnected -> RECOVERING
        assertEquals(
            HudStreamState.RECOVERING,
            evaluateHudStreamState(
                isConnected = false,
                displayFps = 60f,
                rttMs = 12f,
                lossPct = 0f,
                fecUnrecFrames = 0,
                lastVideoFrameAtMs = now,
                lastTelemetryAtMs = now,
                nowMs = now,
            ),
        )
    }

    @Test fun cycleNextDisplayAndUltrawideResolutionSpec_handleNonContiguousAndUltrawide() {
        val displays = listOf(
            RemoteDisplayItem(
                index = 0,
                deviceName = "\\\\.\\DISPLAY1",
                friendlyName = "DISP0",
                width = 1920,
                height = 1080,
                refreshHz = 60,
                scalePct = 100,
                isPrimary = true,
                isVirtual = false,
            ),
            RemoteDisplayItem(
                index = 2,
                deviceName = "\\\\.\\DISPLAY3",
                friendlyName = "DISP2",
                width = 3440,
                height = 1440,
                refreshHz = 144,
                scalePct = 100,
                isPrimary = false,
                isVirtual = false,
            ),
            RemoteDisplayItem(
                index = 5,
                deviceName = "\\\\.\\DISPLAY6",
                friendlyName = "DISP5",
                width = 2560,
                height = 1440,
                refreshHz = 60,
                scalePct = 100,
                isPrimary = false,
                isVirtual = true,
            ),
        )
        assertEquals(2, resolveNextDisplayItem(displays, 0)?.index)
        assertEquals(5, resolveNextDisplayItem(displays, 2)?.index)
        assertEquals(0, resolveNextDisplayItem(displays, 5)?.index)
        assertEquals(0, resolveNextDisplayItem(displays, 99)?.index)
        assertNull(resolveNextDisplayItem(emptyList(), 0))

        // Ultrawide 3440x1440 must keep exact WxH rather than mapping 1440P -> 2560x1440
        assertEquals(
            "3440x1440",
            resolveActiveResolutionSpec(
                activeWidth = 3440,
                activeHeight = 1440,
                displayWidth = 3440,
                displayHeight = 1440,
                selectedScalePct = 100,
                superResActive = false,
                selectedResolution = "1920x1080",
            ),
        )
        assertEquals(
            "3840x2160",
            resolveActiveResolutionSpec(
                activeWidth = 3840,
                activeHeight = 2160,
                displayWidth = 1920,
                displayHeight = 1080,
                selectedScalePct = 100,
                superResActive = true,
                selectedResolution = "1920x1080",
            ),
        )
    }

    @Test fun keepAliveFileTransferTracker_isolatesConcurrentSources() {
        val tracker = KeepAliveFileTransferTracker()
        assertFalse(tracker.isActive)
        tracker.update(QlinkKeepAliveService.FILE_SOURCE_SCREEN, active = true, label = "上传 report.pdf")
        tracker.update(QlinkKeepAliveService.FILE_SOURCE_MODAL, active = true, label = "下载 build.zip")
        assertTrue(tracker.isActive)
        assertEquals("下载 build.zip", tracker.currentLabel)

        // Closing modal must NOT clear screen's active lease
        tracker.update(QlinkKeepAliveService.FILE_SOURCE_MODAL, active = false)
        assertTrue(tracker.isActive)
        assertEquals("上传 report.pdf", tracker.currentLabel)

        tracker.update(QlinkKeepAliveService.FILE_SOURCE_SCREEN, active = false)
        assertFalse(tracker.isActive)
        assertEquals("", tracker.currentLabel)
    }
}
