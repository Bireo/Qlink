package io.qlink.viewer

internal class EarlyIdrBuffer {
    data class Frame(
        val sessionGen: Long,
        val codec: Int,
        val keyframe: Boolean,
        val rtpTs90k: Int,
        val data: ByteArray,
    )

    private var latestGeneration = 0L
    private var buffered: Frame? = null

    @Synchronized fun begin(generation: Long) {
        if (generation < latestGeneration) return
        latestGeneration = generation
        buffered = null
    }

    @Synchronized fun bufferIfSurfaceAbsent(
        sessionGen: Long,
        codec: Int,
        keyframe: Boolean,
        rtpTs90k: Int,
        data: ByteArray,
        currentSessionGen: Long,
    ): Boolean {
        if (sessionGen != currentSessionGen || currentSessionGen < latestGeneration ||
            !keyframe || data.isEmpty()) return false
        latestGeneration = currentSessionGen
        buffered = Frame(
                sessionGen = sessionGen,
                codec = codec,
                keyframe = true,
                rtpTs90k = rtpTs90k,
                data = data.copyOf(),
            )
        return true
    }

    @Synchronized fun consumeForSurface(currentSessionGen: Long): Frame? {
        if (currentSessionGen < latestGeneration) return null // late old Surface
        latestGeneration = currentSessionGen
        val frame = buffered
        buffered = null
        return frame?.takeIf { it.sessionGen == currentSessionGen }
    }

    @Synchronized fun clear() {
        buffered = null
    }
}
