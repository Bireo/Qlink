package io.qlink.viewer

import java.util.ArrayDeque

/**
 * 调用方需持有序列化锁。一旦发生参考帧丢失，后续全部依赖 P 帧均失效，必须置位
 * `needsKeyframe = true` 并拒绝入队，直到新 IDR 到达以杜绝解码花屏。
 */
internal class KeyframeQueue<T>(
    private val capacity: Int,
    private val keepPendingIdr: Boolean = false,
) {
    init { require(capacity > 0) }
    private val frames = ArrayDeque<T>()
    private var needsKeyframe = true
    private var idrAtHead = false

    fun offer(frame: T, keyframe: Boolean): Boolean {
        if (keyframe) {
            // 关键帧到达：立即清空全部积压旧帧，解除缺帧锁定并入队最新画面
            frames.clear()
            needsKeyframe = false
            idrAtHead = true
        } else if (needsKeyframe) {
            return false
        } else if (frames.size >= capacity) {
            // Give the first IDR a chance to start the codec under bursty
            // ingress. No frame after the gap can use the broken P chain.
            if (keepPendingIdr && idrAtHead) {
                while (frames.size > 1) frames.removeLast()
                needsKeyframe = true
            } else {
                clear()
            }
            return false
        }
        frames.addLast(frame)
        return true
    }

    fun requireKeyframe() {
        needsKeyframe = true
    }
    fun size(): Int = frames.size
    fun isEmpty(): Boolean = frames.isEmpty()
    fun pollFirst(): T? {
        idrAtHead = false
        return frames.pollFirst()
    }
    fun clear() {
        frames.clear()
        idrAtHead = false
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
