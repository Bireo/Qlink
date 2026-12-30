package io.qlink.viewer

import java.io.File
import java.io.IOException
import java.io.InputStream
import java.security.MessageDigest

/** The UI thread rotates this fence before global teardown; queued UI/IO callbacks retain
 * the ticket they observed in their original account. Ordinary desktop retries do not rotate it. */
internal class ToolAccountFence {
    @Volatile private var state = 1L
    @Synchronized fun pause() { if (state > 0L) state = -state - 1L }
    @Synchronized fun resume() { if (state < 0L) state = -state }
    fun capture() = state.takeIf { it > 0L } ?: 0L
    fun current(ticket: Long) = ticket > 0L && state == ticket
    // Snapshot while the original account is still live; never ask again from the IO worker.
    fun bindNative(ticket: Long, generation: () -> Long): Long {
        if (!current(ticket)) return -1L
        val native = generation()
        return if (native >= 0L && current(ticket)) native else -1L
    }
}

/** A system picker can return after navigation or account changes. Never rediscover the
 * upload destination in the result callback: accept only an unchanged initiating owner. */
internal data class UploadSelection(val accountTicket: Long, val service: String, val target: String, val directory: String, val mobile: Boolean)
internal class UploadPickerFence {
    private var inFlight: UploadSelection? = null
    @Synchronized fun begin(selection: UploadSelection): Boolean {
        if (selection.accountTicket <= 0L || selection.service.isBlank() || selection.target.isBlank() || inFlight != null) return false
        inFlight = selection
        return true
    }
    @Synchronized fun take(current: UploadSelection): UploadSelection? {
        val saved = inFlight
        inFlight = null
        return saved?.takeIf { it == current }
    }
    @Synchronized fun cancel() { inFlight = null }
}

internal object IsolatedTransferFiles {
    /** A provider may return null, fail midway, or revoke access. Never open a stale
     * same-name cache entry; only the private temp created by this invocation is deleted. */
    private val owned = java.util.concurrent.ConcurrentHashMap.newKeySet<String>()
    fun discardUpload(file: File) { if (owned.remove(file.absolutePath)) file.delete() }
    fun stage(cache: File, current: () -> Boolean, expectedLength: Long? = null, open: () -> InputStream?): Result<File> {
        var scratch: File? = null
        return try {
            if (!current()) throw IOException("传输已取消")
            val file = File.createTempFile("qlink-send-", ".tmp", cache).also { scratch = it }
            val input = open() ?: throw IOException("所选文件无法读取")
            input.use { source ->
                file.outputStream().use { target ->
                    val buf = ByteArray(64 * 1024)
                    while (true) {
                        if (!current()) throw IOException("传输已取消")
                        val count = source.read(buf)
                        if (count < 0) break
                        target.write(buf, 0, count)
                    }
                }
            }
            if (!current()) throw IOException("传输已取消")
            if (expectedLength != null && expectedLength >= 0 && expectedLength != file.length()) throw IOException("所选文件读取不完整")
            owned.add(file.absolutePath)
            Result.success(file)
        } catch (e: Exception) { scratch?.delete(); Result.failure(e) }
    }
    fun <T> upload(cache: File, current: () -> Boolean, open: () -> InputStream?, expectedLength: Long? = null, send: (File) -> Result<T>): Result<T> {
        val file = stage(cache, current, expectedLength, open).getOrElse { return Result.failure(it) }
        return try { if (current()) send(file) else Result.failure(IOException("传输已取消")) }
        catch (e: Exception) { Result.failure(e) } finally { discardUpload(file) }
    }
    fun leaf(raw: String): String =
        raw.substringAfterLast('/').substringAfterLast('\\').trim().takeIf { it.isNotBlank() && it != "." && it != ".." } ?: "download.bin"

    /** Reserve a previously nonexistent name. A failed copy removes only this new output,
     * leaving both any preexisting download and the resumable source untouched. */
    fun publishLegacy(part: File, dir: File, desired: String): File {
        if (!part.isFile) throw IOException("下载暂存文件不存在")
        if (!dir.isDirectory && !dir.mkdirs()) throw IOException("下载目录不可用")
        val name = leaf(desired)
        val dot = name.lastIndexOf('.').takeIf { it > 0 } ?: name.length
        val base = name.substring(0, dot); val ext = name.substring(dot)
        for (i in 0 until 4096) {
            val dst = File(dir, if (i == 0) name else "$base ($i)$ext")
            if (!dst.createNewFile()) continue
            try {
                val size = part.length()
                dst.outputStream().use { out ->
                    val n = part.inputStream().use { it.copyTo(out, 64 * 1024) }
                    if (n != size) throw IOException("文件未完整保存")
                    out.fd.sync()
                }
            } catch (e: Exception) { dst.delete(); throw e }
            part.delete()
            return dst
        }
        throw IOException("无法分配新文件名")
    }

    /** Scope separates accounts, signalling services, targets and entire remote paths.
     * Legacy basename-only partials remain untouched; no guessed cross-account migration. */
    fun partial(root: File, account: String, hub: String, target: String, remotePath: String): File {
        require(account.isNotBlank() && hub.isNotBlank() && target.isNotBlank() && remotePath.isNotBlank())
        val digest = MessageDigest.getInstance("SHA-256")
        for (v in listOf("qlink-partial-v2", account, hub, target, remotePath)) {
            val data = v.toByteArray(Charsets.UTF_8)
            for (shift in listOf(24, 16, 8, 0)) digest.update((data.size ushr shift).toByte())
            digest.update(data)
        }
        val hex = digest.digest().joinToString("") { "%02x".format(java.util.Locale.ROOT, it.toInt() and 255) }
        return File(root, "v2-$hex.qlinkpart")
    }

    private val writers = java.util.concurrent.ConcurrentHashMap<String, Any>()
    fun acquire(file: File): AutoCloseable? {
        val key = file.absolutePath
        val owner = Any()
        if (writers.putIfAbsent(key, owner) != null) return null
        return AutoCloseable { writers.remove(key, owner) }
    }
}
