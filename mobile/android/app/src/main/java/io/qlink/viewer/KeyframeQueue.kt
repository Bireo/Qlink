package io.qlink.viewer

import java.util.ArrayDeque

/** Callers serialize access. A dropped reference invalidates all following delta frames. */
internal class KeyframeQueue<T>(private val capacity: Int) {
    init { require(capacity > 0) }
    private val frames = ArrayDeque<T>()
    private var needsKeyframe = true

    fun offer(frame: T, keyframe: Boolean): Boolean {
        if (keyframe) {
            frames.clear()
            needsKeyframe = false
        } else if (needsKeyframe) {
            return false
        } else if (frames.size >= capacity) {
            clear()
            return false
        }
        frames.addLast(frame)
        return true
    }

    fun isEmpty(): Boolean = frames.isEmpty()
    fun pollFirst(): T? = frames.pollFirst()
    fun clear() {
        frames.clear()
        needsKeyframe = true
    }
}

/** A keyframe flag is only advisory; only a type-5 Annex-B slice restores references. */
internal fun containsAnnexBIdr(data: ByteArray): Boolean {
    var i = 0
    while (i + 3 < data.size) {
        if (data[i] == 0.toByte() && data[i + 1] == 0.toByte()) {
            val header = when {
                data[i + 2] == 1.toByte() -> i + 3
                i + 4 < data.size && data[i + 2] == 0.toByte() && data[i + 3] == 1.toByte() -> i + 4
                else -> -1
            }
            if (header >= 0 && (data[header].toInt() and 0x1f) == 5) return true
        }
        i++
    }
    return false
}
