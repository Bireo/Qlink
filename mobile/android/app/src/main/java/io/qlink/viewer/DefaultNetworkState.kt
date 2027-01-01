package io.qlink.viewer

/**
 * Single-owner state for the default network callback. Always apply events and
 * consume timers on the same dispatcher. Snapshots come from the callback itself.
 */
internal class DefaultNetworkState<N : Any>(
    initiallyOffline: Boolean = false,
    initialNetwork: N? = null,
) {
    class Timer(val delayMs: Long)
    data class Change(val cellular: Boolean?, val timer: Timer?)

    private var current: N? = initialNetwork
    // A first route after a known offline start is a recovery, even without onLost.
    private var initialized = initiallyOffline || initialNetwork != null
    private var cellular: Boolean? = null
    private var validated = false
    private var hadInternet = false
    private var routeSignature: String? = null
    private var localRoute = false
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
        routeSignature = null
        localRoute = false
        timer = null
        return Change(null, null)
    }

    fun lost(network: N): Change? {
        if (network != current) return null
        current = null
        timer = null
        return Change(false, null)
    }

    // A VPN, new gateway or renewed Wi-Fi address can change the route
    // without replacing Android's default Network object.
    fun route(network: N, signature: String, hasLocalAddress: Boolean): Change? {
        if (network != current || (routeSignature == signature && localRoute == hasLocalAddress)) return null
        val changed = routeSignature != null
        routeSignature = signature
        localRoute = hasLocalAddress
        if (changed) pending = true
        if (cellular == null || !pending) return null
        return schedule()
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
        return schedule()
    }

    private fun schedule(): Change {
        // LAN-only Wi-Fi can carry direct sessions even without Internet
        // validation. An address-less interface is not ready to rebind.
        timer = when {
            !pending -> null
            validated -> Timer(180L)
            !hadInternet && localRoute && cellular == false -> Timer(350L)
            hadInternet -> Timer(1_600L)
            else -> null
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
