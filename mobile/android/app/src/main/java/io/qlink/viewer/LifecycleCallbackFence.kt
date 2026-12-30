package io.qlink.viewer

/** A short callback admission fence. Retirement drops queued old-owner
 * notifications before they can invoke a new or destroyed native client.
 * Keep the enclosed operation short/nonblocking (do not run Binder IO here). */
internal class LifecycleCallbackFence {
    @Volatile private var live = true
    fun current(): Boolean = live
    @Synchronized fun emit(block: () -> Unit): Boolean {
        if (!live) return false
        block()
        return true
    }
    @Synchronized fun retire() { live = false }
}
