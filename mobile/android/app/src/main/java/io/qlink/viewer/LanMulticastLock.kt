package io.qlink.viewer

import android.content.Context
import android.net.wifi.WifiManager

/**
 * Safe, non-reference-counted wrapper around [WifiManager.MulticastLock] for LAN discovery
 * (`239.255.77.77:38443`) so Wi-Fi hardware filters do not silently drop multicast packets.
 */
class LanMulticastLock(context: Context) {
    private val appContext = context.applicationContext
    private val lockGuard = Any()
    private var multicastLock: WifiManager.MulticastLock? = null

    fun acquire(): Boolean = synchronized(lockGuard) {
        runCatching {
            val existing = multicastLock
            if (existing != null && existing.isHeld) return@runCatching true
            val wifiManager = appContext.getSystemService(Context.WIFI_SERVICE) as? WifiManager
                ?: return@runCatching false
            val lock = existing ?: wifiManager.createMulticastLock(LOCK_TAG).apply {
                setReferenceCounted(false)
                multicastLock = this
            }
            if (!lock.isHeld) {
                lock.acquire()
            }
            lock.isHeld
        }.getOrDefault(false)
    }

    fun release() {
        synchronized(lockGuard) {
            runCatching {
                val lock = multicastLock
                if (lock != null && lock.isHeld) {
                    lock.release()
                }
            }
        }
    }

    fun isHeld(): Boolean = synchronized(lockGuard) {
        runCatching { multicastLock?.isHeld == true }.getOrDefault(false)
    }

    inline fun <T> use(block: () -> T): T {
        acquire()
        return try {
            block()
        } finally {
            release()
        }
    }

    companion object {
        const val LOCK_TAG = "qlink-lan-discovery"
    }
}
