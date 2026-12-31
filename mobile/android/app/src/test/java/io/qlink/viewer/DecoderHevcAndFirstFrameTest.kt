package io.qlink.viewer

import android.media.MediaCodec
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.ByteArrayOutputStream
import java.nio.ByteBuffer

class DecoderHevcAndFirstFrameTest {

    private class BitWriter {
        private val out = ByteArrayOutputStream()
        private var curByte = 0
        private var bitCount = 0

        fun writeBits(value: Int, count: Int) {
            for (i in (count - 1) downTo 0) {
                curByte = (curByte shl 1) or ((value ushr i) and 1)
                bitCount += 1
                if (bitCount == 8) {
                    out.write(curByte)
                    curByte = 0
                    bitCount = 0
                }
            }
        }

        fun writeUe(value: Int) {
            val codeNum = value + 1
            val bits = 32 - Integer.numberOfLeadingZeros(codeNum)
            val leadingZeros = bits - 1
            repeat(leadingZeros) { writeBits(0, 1) }
            writeBits(codeNum, bits)
        }

        fun toRbspBytes(): ByteArray {
            if (bitCount > 0) {
                out.write(curByte shl (8 - bitCount))
            }
            return out.toByteArray()
        }
    }

    private fun insertEmulationPrevention(rbsp: ByteArray): ByteArray {
        val out = ByteArrayOutputStream()
        var zeros = 0
        for (b in rbsp) {
            val v = b.toInt() and 0xFF
            if (zeros >= 2 && v <= 3) {
                out.write(3)
                zeros = 0
            }
            out.write(v)
            zeros = if (v == 0) zeros + 1 else 0
        }
        return out.toByteArray()
    }

    private fun buildH264Sps(width: Int, height: Int): ByteArray {
        val codedW = ((width + 15) / 16) * 16
        val codedH = ((height + 15) / 16) * 16
        val cropRight = (codedW - width) / 2
        val cropBottom = (codedH - height) / 2

        val bw = BitWriter()
        bw.writeBits(100, 8) // profile_idc = High
        bw.writeBits(0, 8)   // constraint flags
        bw.writeBits(42, 8)  // level_idc
        bw.writeUe(0)        // sps_id
        bw.writeUe(1)        // chroma_format_idc = 4:2:0
        bw.writeUe(0)        // bit_depth_luma_minus8
        bw.writeUe(0)        // bit_depth_chroma_minus8
        bw.writeBits(0, 1)   // qpprime_y_zero_transform_bypass_flag
        bw.writeBits(0, 1)   // seq_scaling_matrix_present_flag
        bw.writeUe(0)        // log2_max_frame_num_minus4
        bw.writeUe(0)        // pic_order_cnt_type
        bw.writeUe(0)        // log2_max_pic_order_cnt_lsb_minus4
        bw.writeUe(1)        // max_num_ref_frames
        bw.writeBits(0, 1)   // gaps_in_frame_num_value_allowed_flag
        bw.writeUe(codedW / 16 - 1)
        bw.writeUe(codedH / 16 - 1)
        bw.writeBits(1, 1)   // frame_mbs_only_flag
        bw.writeBits(1, 1)   // direct_8x8_inference_flag
        if (cropRight > 0 || cropBottom > 0) {
            bw.writeBits(1, 1)
            bw.writeUe(0)
            bw.writeUe(cropRight)
            bw.writeUe(0)
            bw.writeUe(cropBottom)
        } else {
            bw.writeBits(0, 1)
        }
        val nalBody = insertEmulationPrevention(bw.toRbspBytes())
        return byteArrayOf(0x67) + nalBody
    }

    private fun buildHevcSps(
        width: Int,
        height: Int,
        codedWidth: Int = width,
        codedHeight: Int = height,
        maxSubLayersMinus1: Int = 0,
    ): ByteArray {
        val bw = BitWriter()
        bw.writeBits(0, 4) // sps_video_parameter_set_id
        bw.writeBits(maxSubLayersMinus1, 3)
        bw.writeBits(1, 1) // sps_temporal_id_nesting_flag

        // profile_tier_level(1, maxSubLayersMinus1): 96 bits (with 0x00 bytes -> exercises emulation prevention 0x03)
        bw.writeBits(0, 2)
        bw.writeBits(0, 1)
        bw.writeBits(1, 5) // Main profile
        bw.writeBits(0, 32)
        bw.writeBits(0, 4)
        bw.writeBits(0, 22)
        bw.writeBits(0, 22)
        bw.writeBits(153, 8) // level 5.1

        if (maxSubLayersMinus1 > 0) {
            for (i in 0 until maxSubLayersMinus1) {
                bw.writeBits(0, 1) // sub_layer_profile_present_flag
                bw.writeBits(0, 1) // sub_layer_level_present_flag
            }
            for (i in maxSubLayersMinus1 until 8) {
                bw.writeBits(0, 2)
            }
        }

        bw.writeUe(0) // sps_seq_parameter_set_id
        bw.writeUe(1) // chroma_format_idc = 4:2:0
        bw.writeUe(codedWidth)
        bw.writeUe(codedHeight)
        val cropRight = (codedWidth - width) / 2
        val cropBottom = (codedHeight - height) / 2
        if (cropRight > 0 || cropBottom > 0) {
            bw.writeBits(1, 1)
            bw.writeUe(0)
            bw.writeUe(cropRight)
            bw.writeUe(0)
            bw.writeUe(cropBottom)
        } else {
            bw.writeBits(0, 1)
        }
        val nalBody = insertEmulationPrevention(bw.toRbspBytes())
        return byteArrayOf(0x42, 0x01) + nalBody
    }

    @Test
    fun parsesH264AndHevcSpsDimensionsFor2kAnd4kDesktops() {
        assertEquals(1920 to 1080, parseSpsDimensions(buildH264Sps(1920, 1080)))
        assertEquals(2560 to 1440, parseSpsDimensions(buildH264Sps(2560, 1440)))
        assertEquals(3840 to 2160, parseSpsDimensions(buildH264Sps(3840, 2160)))

        assertEquals(1920 to 1080, parseHevcSpsDimensions(buildHevcSps(1920, 1080, codedWidth = 1920, codedHeight = 1088)))
        assertEquals(2560 to 1440, parseHevcSpsDimensions(buildHevcSps(2560, 1440)))
        assertEquals(2560 to 1600, parseHevcSpsDimensions(buildHevcSps(2560, 1600, maxSubLayersMinus1 = 1)))
        assertEquals(3840 to 2160, parseHevcSpsDimensions(buildHevcSps(3840, 2160)))

        assertNull(parseHevcSpsDimensions(null))
        assertNull(parseHevcSpsDimensions(byteArrayOf(0x40, 0x01, 0x00, 0x00))) // VPS (NAL 32), not SPS
        assertNull(parseHevcSpsDimensions(byteArrayOf(0x42, 0x01, 0x00)))
    }

    @Test
    fun adaptivePlaybackBoundsAppliedToBothHwProfilesWhenSupportedAndOmittedOtherwise() {
        val ll = computeAdaptiveFormatBounds(
            width = 2560,
            height = 1440,
            profile = PROFILE_HW_LOW_LATENCY,
            adaptiveSupported = true,
            capMaxWidth = 3840,
            capMaxHeight = 2160,
            supportsPair = { w, h -> w == 3840 && h == 2160 },
        )
        assertEquals(AdaptiveBounds(3840, 2160), ll)

        val compat = computeAdaptiveFormatBounds(
            width = 2560,
            height = 1440,
            profile = PROFILE_HW_COMPAT,
            adaptiveSupported = true,
            capMaxWidth = 3840,
            capMaxHeight = 2160,
            supportsPair = { w, h -> w == 3840 && h == 2160 },
        )
        assertEquals(AdaptiveBounds(3840, 2160), compat)

        val capped1080p = computeAdaptiveFormatBounds(
            width = 1280,
            height = 720,
            profile = PROFILE_HW_COMPAT,
            adaptiveSupported = true,
            capMaxWidth = 1920,
            capMaxHeight = 1080,
            supportsPair = { w, h -> w == 1920 && h == 1080 },
        )
        assertEquals(AdaptiveBounds(1920, 1080), capped1080p)

        assertNull(computeAdaptiveFormatBounds(2560, 1440, PROFILE_HW_LOW_LATENCY, adaptiveSupported = false))
        assertNull(computeAdaptiveFormatBounds(2560, 1440, PROFILE_HW_COMPAT, adaptiveSupported = false))
        assertNull(computeAdaptiveFormatBounds(1920, 1080, PROFILE_SW_COMPAT, adaptiveSupported = true))
    }

    @Test
    fun oversizedIdrCoalescesConfigNalsAndMinimizesPartialFrameSplits() {
        val vps = byteArrayOf(0, 0, 0, 1, 0x40, 0x01, 0x0C)
        val sps = byteArrayOf(0, 0, 0, 1) + buildHevcSps(2560, 1440)
        val pps = byteArrayOf(0, 0, 0, 1, 0x44, 0x01, 0xC1.toByte())
        val sei = byteArrayOf(0, 0, 0, 1, 0x4E, 0x01, 0x05, 0x11, 0x22)
        val slice0 = byteArrayOf(0, 0, 0, 1, 0x26, 0x01) + ByteArray(600) { 0x3A }
        val slice1 = byteArrayOf(0, 0, 0, 1, 0x26, 0x01) + ByteArray(600) { 0x4B }
        val fullAu = vps + sps + pps + sei + slice0 + slice1

        // 1. Fits inside single buffer -> 1 KEY_FRAME chunk, 0 PARTIAL_FRAME, 0 CODEC_CONFIG
        val single = planAnnexBSubmissions(fullAu, maxChunkBytes = 4096, isIdr = true, isHevc = true)
        assertEquals(1, single.size)
        assertEquals(MediaCodec.BUFFER_FLAG_KEY_FRAME, single[0].flags)

        // 2. Picture NALs fit together when config is coalesced -> exactly 1 CODEC_CONFIG + 1 KEY_FRAME (no PARTIAL_FRAME!)
        val configLen = vps.size + sps.size + pps.size
        val picLen = sei.size + slice0.size + slice1.size
        val exactPicCap = picLen
        assertTrue(fullAu.size > exactPicCap && configLen < exactPicCap)
        val twoChunks = planAnnexBSubmissions(fullAu, maxChunkBytes = exactPicCap, isIdr = true, isHevc = true)
        assertEquals(2, twoChunks.size)
        assertEquals(MediaCodec.BUFFER_FLAG_CODEC_CONFIG, twoChunks[0].flags)
        assertEquals(configLen, twoChunks[0].bytes.size)
        assertEquals(MediaCodec.BUFFER_FLAG_KEY_FRAME, twoChunks[1].flags)
        assertEquals(picLen, twoChunks[1].bytes.size)

        // 3. Picture NALs exceed cap -> coalesced config + packed picture chunks, PARTIAL_FRAME only on non-final chunk
        val split = planAnnexBSubmissions(fullAu, maxChunkBytes = 700, isIdr = true, isHevc = true)
        assertEquals(3, split.size)
        assertEquals(MediaCodec.BUFFER_FLAG_CODEC_CONFIG, split[0].flags)
        assertEquals(MediaCodec.BUFFER_FLAG_KEY_FRAME or MediaCodec.BUFFER_FLAG_PARTIAL_FRAME, split[1].flags)
        assertEquals(MediaCodec.BUFFER_FLAG_KEY_FRAME, split[2].flags)
    }

    @Test
    fun hevcFallbackStateMachineBreaksDeadlockAndRetriesUntilH264IdrArrives() {
        val sm = DecoderFallbackStateMachine()
        sm.activeCodecType = CODEC_HEVC
        sm.codecProfile = PROFILE_HW_LOW_LATENCY
        sm.firstIdrSubmittedMs = 1_000L

        // 900ms stall on HW_LOW_LATENCY -> tries HW_COMPAT once without requesting H.264 fallback yet
        val act1 = sm.onTick(nowMs = 1_900L, hasActiveCodec = true, hasSubmittedOutput = false)
        assertEquals(DecoderFallbackStateMachine.WatchdogAction.AdvanceProfile(PROFILE_HW_COMPAT), act1)
        assertFalse(sm.hevcFallbackRequested)

        // If HW_COMPAT fails configure() -> immediately requests HEVC->H264 fallback
        assertTrue(sm.onHevcConfigureFailed(nowMs = 2_000L))
        assertTrue(sm.hevcFallbackRequested)

        // Trailing HEVC frames are dropped; retry happens every 1000ms even with no active codec
        assertEquals(
            DecoderFallbackStateMachine.IncomingAction.Drop,
            sm.onIncomingFrame(CODEC_HEVC, hasIdr = true, nowMs = 2_500L),
        )
        assertEquals(
            DecoderFallbackStateMachine.WatchdogAction.None,
            sm.onTick(nowMs = 2_500L, hasActiveCodec = false, hasSubmittedOutput = false),
        )
        assertEquals(
            DecoderFallbackStateMachine.WatchdogAction.RequestHevcFallback("android_hevc_fallback_retry"),
            sm.onTick(nowMs = 3_000L, hasActiveCodec = false, hasSubmittedOutput = false),
        )

        // A stray H.264 P-frame must NOT clear hevcFallbackRequested prematurely
        assertEquals(
            DecoderFallbackStateMachine.IncomingAction.Process,
            sm.onIncomingFrame(CODEC_H264, hasIdr = false, nowMs = 3_100L),
        )
        assertTrue(sm.hevcFallbackRequested)

        // An H.264 IDR arrives -> clears fallback state and stops retries
        assertEquals(
            DecoderFallbackStateMachine.IncomingAction.Process,
            sm.onIncomingFrame(CODEC_H264, hasIdr = true, nowMs = 3_200L),
        )
        assertFalse(sm.hevcFallbackRequested)
        assertEquals(
            DecoderFallbackStateMachine.WatchdogAction.None,
            sm.onTick(nowMs = 5_000L, hasActiveCodec = true, hasSubmittedOutput = true),
        )

        // Also verify HW_COMPAT 900ms stall path directly triggers immediate HEVC->H264 fallback
        sm.reset()
        sm.activeCodecType = CODEC_HEVC
        sm.codecProfile = PROFILE_HW_COMPAT
        sm.firstIdrSubmittedMs = 10_000L
        assertEquals(
            DecoderFallbackStateMachine.WatchdogAction.RequestHevcFallback("android_hevc_watchdog_900ms"),
            sm.onTick(nowMs = 10_900L, hasActiveCodec = true, hasSubmittedOutput = false),
        )
        assertTrue(sm.hevcFallbackRequested)
    }

    @Test
    fun submittedOutputPreventsCodecFallbackWhileRenderFeedbackIsDelayed() {
        val sm = DecoderFallbackStateMachine().apply {
            activeCodecType = CODEC_HEVC
            codecProfile = PROFILE_HW_COMPAT
            firstIdrSubmittedMs = 1_000L
        }
        val readiness = SurfaceFrameReadiness()
        readiness.reset(epoch = 1, resetFirstFrame = true)
        readiness.onSubmitted(1, 400)
        assertFalse(readiness.firstFrameReady)
        assertEquals(
            DecoderFallbackStateMachine.WatchdogAction.None,
            sm.onTick(nowMs = 5_000L, hasActiveCodec = true, hasSubmittedOutput = true),
        )
        assertFalse(sm.hevcFallbackRequested)
        assertEquals(true, readiness.onRendered(1, 400))
        assertTrue(readiness.firstFrameReady)
        assertEquals(null, readiness.onRendered(1, 400))
    }

    @Test
    fun textureAcquisitionConfirmsOnlyCurrentSubmittedFrames() {
        val readiness = SurfaceFrameReadiness()
        readiness.reset(epoch = 1, resetFirstFrame = true)
        readiness.onSubmitted(1, 400)
        readiness.reset(epoch = 2, resetFirstFrame = true)
        readiness.onSubmitted(1, 500)
        readiness.onSubmitted(2, 600)

        assertEquals(null, readiness.onRendered(1, 400))
        assertEquals(null, readiness.onRendered(2, 400))
        assertFalse(readiness.onTextureAcquired(2, 500))
        assertFalse(readiness.firstFrameReady)
        assertTrue(readiness.onTextureAcquired(2, 600))
        assertEquals(false, readiness.onRendered(2, 600))
        assertTrue(readiness.firstFrameReady)

        readiness.reset(epoch = 3, resetFirstFrame = false)
        assertTrue(readiness.firstFrameReady)
        assertEquals(null, readiness.onRendered(3, 600))
        readiness.reset(epoch = 4, resetFirstFrame = true)
        assertFalse(readiness.firstFrameReady)
    }

    @Test
    fun earlyIdrBufferIsolatesSessionsAndPreservesIdrAcrossSurfaceAttachRace() {
        val buf = EarlyIdrBuffer()
        val idr1 = byteArrayOf(0, 0, 0, 1, 0x65, 0x11)
        val pFrame = byteArrayOf(0, 0, 0, 1, 0x41, 0x22)
        val idr2 = byteArrayOf(0, 0, 0, 1, 0x65, 0x33)

        // Stale session frame ignored
        assertFalse(buf.bufferIfSurfaceAbsent(sessionGen = 1L, codec = CODEC_H264, keyframe = true, rtpTs90k = 90, data = idr1, currentSessionGen = 2L))

        // Valid IDR for session 2 buffered; subsequent P-frame does not overwrite it
        assertTrue(buf.bufferIfSurfaceAbsent(sessionGen = 2L, codec = CODEC_H264, keyframe = true, rtpTs90k = 180, data = idr1, currentSessionGen = 2L))
        assertFalse(buf.bufferIfSurfaceAbsent(sessionGen = 2L, codec = CODEC_H264, keyframe = false, rtpTs90k = 270, data = pFrame, currentSessionGen = 2L))

        // Session 3 starts before surface attaches -> stale session 2 frame must NEVER leak into session 3
        assertNull(buf.consumeForSurface(currentSessionGen = 3L))

        // Session 3 receives its own early IDR -> delivered once when surface attaches
        assertTrue(buf.bufferIfSurfaceAbsent(sessionGen = 3L, codec = CODEC_HEVC, keyframe = true, rtpTs90k = 360, data = idr2, currentSessionGen = 3L))
        val consumed = buf.consumeForSurface(currentSessionGen = 3L)
        assertNotNull(consumed)
        assertEquals(3L, consumed!!.sessionGen)
        assertEquals(CODEC_HEVC, consumed.codec)
        assertTrue(consumed.data.contentEquals(idr2))
        assertNull(buf.consumeForSurface(currentSessionGen = 3L))
    }

    @Test
    fun submitPayloadWithSinkPreservesRemainingChunksAndPartialFlagsAcrossShrunkBuffers() {
        // 1. Empty payload must return true without dequeuing any input buffer
        var emptyDequeues = 0
        assertTrue(
            submitPayloadWithSink(
                payload = ByteArray(0),
                isIdr = true,
                isHevc = true,
                ptsUs = 100L,
                isRunning = { true },
                dequeueBuffer = {
                    emptyDequeues += 1
                    0 to ByteBuffer.allocate(256)
                },
                queueBuffer = { _, _, _, _ -> },
            ),
        )
        assertEquals(0, emptyDequeues)

        // 2. Multi-chunk payload where buffer #1 (first picture chunk) has smaller capacity than chunk #1:
        //    must split chunk #1 with PARTIAL_FRAME on all sub-buffers (because chunk #2 follows!)
        //    AND still submit chunk #2 with KEY_FRAME and no PARTIAL_FRAME.
        val vps = byteArrayOf(0, 0, 0, 1, 0x40, 0x01, 0x0C)
        val sps = byteArrayOf(0, 0, 0, 1) + buildHevcSps(2560, 1440)
        val pps = byteArrayOf(0, 0, 0, 1, 0x44, 0x01, 0xC1.toByte())
        val slice0 = byteArrayOf(0, 0, 0, 1, 0x26, 0x01) + ByteArray(600) { 0x3A }
        val slice1 = byteArrayOf(0, 0, 0, 1, 0x26, 0x01) + ByteArray(600) { 0x4B }
        val fullAu = vps + sps + pps + slice0 + slice1

        // First buffer capacity = 700 -> planAnnexBSubmissions produces 3 chunks:
        //   [0] CODEC_CONFIG (vps+sps+pps)
        //   [1] KEY_FRAME | PARTIAL_FRAME (slice0, 606 bytes)
        //   [2] KEY_FRAME (slice1, 606 bytes)
        // Simulate subsequent dequeued buffers: [1]=250B, [2]=250B, [3]=250B (sub-slices of slice0), [4]=700B (slice1)
        val bufferPool = listOf(
            ByteBuffer.allocate(700),
            ByteBuffer.allocate(250),
            ByteBuffer.allocate(250),
            ByteBuffer.allocate(250),
            ByteBuffer.allocate(700),
        )
        var nextIdx = 0
        data class Queued(val idx: Int, val bytes: ByteArray, val ptsUs: Long, val flags: Int)
        val queued = ArrayList<Queued>()

        val ok = submitPayloadWithSink(
            payload = fullAu,
            isIdr = true,
            isHevc = true,
            ptsUs = 42_000L,
            isRunning = { true },
            dequeueBuffer = {
                val idx = nextIdx++
                idx to bufferPool[idx]
            },
            queueBuffer = { idx, len, ptsUs, flags ->
                val b = ByteArray(len)
                val src = bufferPool[idx].duplicate()
                src.flip()
                src.get(b)
                queued.add(Queued(idx, b, ptsUs, flags))
            },
        )
        assertTrue(ok)
        assertEquals(5, queued.size)

        // Chunk 0: CODEC_CONFIG without PARTIAL_FRAME
        assertEquals(MediaCodec.BUFFER_FLAG_CODEC_CONFIG, queued[0].flags)
        assertTrue((vps + sps + pps).contentEquals(queued[0].bytes))

        // Chunk 1 split across 3 sub-buffers (250 + 250 + 106 = 606); ALL 3 must carry PARTIAL_FRAME
        val expectedPartial = MediaCodec.BUFFER_FLAG_KEY_FRAME or MediaCodec.BUFFER_FLAG_PARTIAL_FRAME
        assertEquals(expectedPartial, queued[1].flags)
        assertEquals(expectedPartial, queued[2].flags)
        assertEquals(expectedPartial, queued[3].flags)
        assertTrue(slice0.contentEquals(queued[1].bytes + queued[2].bytes + queued[3].bytes))

        // Chunk 2 (slice1): must NOT be dropped and final chunk must NOT carry PARTIAL_FRAME
        assertEquals(MediaCodec.BUFFER_FLAG_KEY_FRAME, queued[4].flags)
        assertTrue(slice1.contentEquals(queued[4].bytes))
        assertTrue(queued.all { it.ptsUs == 42_000L })

        // 3. Oversized config fallback via queueBufferChunksWithSink keeps CODEC_CONFIG without PARTIAL_FRAME
        val cfgPool = listOf(ByteBuffer.allocate(30), ByteBuffer.allocate(30))
        var cfgIdx = 0
        val cfgFlags = ArrayList<Int>()
        val cfgOk = queueBufferChunksWithSink(
            bytes = vps + sps,
            offset = 0,
            len = (vps + sps).size,
            ptsUs = 99L,
            flags = MediaCodec.BUFFER_FLAG_CODEC_CONFIG,
            preIdx = cfgIdx++,
            preBuf = cfgPool[0],
            moreSlicesInFrame = true,
            isConfigChunk = true,
            isRunning = { true },
            dequeueBuffer = {
                val i = cfgIdx++
                i to cfgPool[i]
            },
            queueBuffer = { _, _, _, flags -> cfgFlags.add(flags) },
        )
        assertTrue(cfgOk)
        assertTrue(cfgFlags.isNotEmpty() && cfgFlags.all { it == MediaCodec.BUFFER_FLAG_CODEC_CONFIG })
    }
}
