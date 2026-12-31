package io.qlink.viewer

/**
 * Single-owner state for the default network callback. Always apply events and
 * consume timers on the same dispatcher. Snapshots come from the callback itself.
 */
internal class DefaultNetworkState<N : Any>(initiallyOffline: Boolean = false) {
    class Timer(val delayMs: Long)
    data class Change(val cellular: Boolean?, val timer: Timer?)

    private var current: N? = null
    // A first route after a known offline start is a recovery, even without onLost.
    private var initialized = initiallyOffline
    private var cellular: Boolean? = null
    private var validated = false
    private var hadInternet = false
    private var pending = false
    private var timer: Timer? = null

    fun available(network: N): Change? {
        if (network == current) return null
        current = network
        pending = initialized
        initialized = true
        cellular = null
        validated = false
        hadInternet = false
        timer = null
        return Change(null, null)
    }

    fun lost(network: N): Change? {
        if (network != current) return null
        current = null
        timer = null
        return Change(false, null)
    }

    fun capabilities(network: N, isCellular: Boolean, internet: Boolean, valid: Boolean): Change? {
        if (network != current) return null
        val usable = internet && valid
        if (cellular == isCellular && validated == usable && hadInternet == internet) return null
        if ((cellular != null && cellular != isCellular) ||
            (validated && !usable) || !internet
        ) {
            pending = true
        }
        cellular = isCellular
        hadInternet = internet
        validated = usable
        // Wait briefly for validation, retaining support for LANs and networks
        // whose internet validation is unavailable. Never signal an offline route.
        timer = when {
            !pending || !internet -> null
            usable -> Timer(220L)
            else -> Timer(1_600L)
        }
        return Change(cellular, timer)
    }

    fun consume(expected: Timer): Boolean {
        if (timer !== expected || current == null) return false
        timer = null
        pending = false
        return true
    }
}
