package io.qlink.viewer

import io.qlink.viewer.remote.ExtendedTelemetry
import io.qlink.viewer.remote.FirstFrameStallDecision
import io.qlink.viewer.remote.localizeCaptureBlockedReason
import io.qlink.viewer.remote.resolveFirstFrameStallDecision
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class FirstFrameWatchdogPolicyTest {

    @Test
    fun silentRelayFallbackWhenZeroVideoRxEvenIfAudioTrafficExists() {
        // Simulate audio-only traffic (bytesRxTotal > 0) while video never arrived (lastVideoFrameAtMs == 0L)
        val telemetryWithAudioOnly = ExtendedTelemetry(
            isRelayOnly = false,
            bytesRxTotal = 48_000L,
        )
        val lastVideoFrameAtMs = 0L
        val decision = resolveFirstFrameStallDecision(
            autoFallbackAlreadyTried = false,
            isOnRelayPath = telemetryWithAudioOnly.isRelayOnly,
            noVideoRx = lastVideoFrameAtMs == 0L,
            allowRelay = true,
            captureBlockedReason = "",
        )
        assertEquals(FirstFrameStallDecision.SilentRelayFallback, decision)
    }

    @Test
    fun doesNotLoopAfterAutoFallbackAlreadyTried() {
        val decision = resolveFirstFrameStallDecision(
            autoFallbackAlreadyTried = true,
            isOnRelayPath = false,
            noVideoRx = true,
            allowRelay = true,
            captureBlockedReason = "",
        )
        assertEquals(
            FirstFrameStallDecision.ShowStallReason("未收到远程画面数据，请检查网络后重试"),
            decision,
        )
    }

    @Test
    fun doesNotFallbackWhenRelayDisallowedOrAlreadyOnRelay() {
        val disallowed = resolveFirstFrameStallDecision(
            autoFallbackAlreadyTried = false,
            isOnRelayPath = false,
            noVideoRx = true,
            allowRelay = false,
            captureBlockedReason = "",
        )
        assertEquals(
            FirstFrameStallDecision.ShowStallReason("未收到远程画面数据，请检查网络后重试"),
            disallowed,
        )

        val alreadyRelay = resolveFirstFrameStallDecision(
            autoFallbackAlreadyTried = false,
            isOnRelayPath = true,
            noVideoRx = true,
            allowRelay = true,
            captureBlockedReason = "",
        )
        assertEquals(
            FirstFrameStallDecision.ShowStallReason("未收到远程画面数据，请检查网络后重试"),
            alreadyRelay,
        )
    }

    @Test
    fun mapsMachineCaptureBlockedCodesToChineseAndPassesThroughChinese() {
        assertNull(localizeCaptureBlockedReason("   "))

        val winlogon = resolveFirstFrameStallDecision(
            autoFallbackAlreadyTried = false,
            isOnRelayPath = false,
            noVideoRx = true,
            allowRelay = true,
            captureBlockedReason = "winlogon_requires_service",
        )
        assertEquals(
            FirstFrameStallDecision.ShowStallReason("被控电脑处于锁屏界面，需启动系统服务或解锁后重试"),
            winlogon,
        )

        val noEncoder = resolveFirstFrameStallDecision(
            autoFallbackAlreadyTried = false,
            isOnRelayPath = false,
            noVideoRx = true,
            allowRelay = true,
            captureBlockedReason = "first_frame_timeout:no_encoder:nvenc_unavailable",
        )
        assertEquals(
            FirstFrameStallDecision.ShowStallReason("被控端视频编码器不可用，请检查显卡驱动或重启被控端后重试"),
            noEncoder,
        )

        val zeroFrames = resolveFirstFrameStallDecision(
            autoFallbackAlreadyTried = false,
            isOnRelayPath = false,
            noVideoRx = true,
            allowRelay = true,
            captureBlockedReason = "first_frame_timeout:zero_frames_dxgi",
        )
        assertEquals(
            FirstFrameStallDecision.ShowStallReason("被控端桌面画面采集超时，请检查显示器状态后重试"),
            zeroFrames,
        )

        val otherAsciiCode = resolveFirstFrameStallDecision(
            autoFallbackAlreadyTried = false,
            isOnRelayPath = false,
            noVideoRx = true,
            allowRelay = true,
            captureBlockedReason = "dxgi_capture:access_denied",
        )
        assertEquals(
            FirstFrameStallDecision.ShowStallReason("被控端桌面画面准备异常，请重试"),
            otherAsciiCode,
        )

        val chineseMessage = resolveFirstFrameStallDecision(
            autoFallbackAlreadyTried = false,
            isOnRelayPath = false,
            noVideoRx = true,
            allowRelay = true,
            captureBlockedReason = "桌面采集权限受限",
        )
        assertEquals(
            FirstFrameStallDecision.ShowStallReason("桌面采集权限受限"),
            chineseMessage,
        )
    }

    @Test
    fun reportsHostPrepareTimeoutWhenVideoFrameArrivedButNotDecoded() {
        val decision = resolveFirstFrameStallDecision(
            autoFallbackAlreadyTried = false,
            isOnRelayPath = false,
            noVideoRx = false,
            allowRelay = true,
            captureBlockedReason = "",
        )
        assertEquals(
            FirstFrameStallDecision.ShowStallReason("被控端桌面画面准备超时，请重试"),
            decision,
        )
    }

    @Test
    fun escalatesToSilentRelayFallbackWhenOnlyCfRelayAllowed() {
        fun evaluate(allowPureRelay: Boolean, allowCfRelay: Boolean) = resolveFirstFrameStallDecision(
            autoFallbackAlreadyTried = false,
            isOnRelayPath = false,
            noVideoRx = true,
            allowRelay = allowPureRelay || allowCfRelay,
            captureBlockedReason = "",
        )

        assertEquals(
            FirstFrameStallDecision.SilentRelayFallback,
            evaluate(allowPureRelay = false, allowCfRelay = true),
        )
        assertEquals(
            FirstFrameStallDecision.ShowStallReason("未收到远程画面数据，请检查网络后重试"),
            evaluate(allowPureRelay = false, allowCfRelay = false),
        )
    }
    @Test fun captureOpenAndEncoderOpenAreDiagnosedSeparately() {
        assertEquals("被控端画面采集无法启动", localizeCaptureBlockedReason("capture_start_failed:capture_open:display=0"))
        assertEquals("被控端视频编码器无法启动", localizeCaptureBlockedReason("capture_start_failed:encoder_open:display=2"))
    }
}
