package io.qlink.viewer

import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test
import java.io.File
import java.nio.file.Files

class MobileFileAgentTest {
    @Test
    fun resolveConfined_allowsSharedRootAndStandardDirectories() {
        val root = Files.createTempDirectory("qlink-mobile-root-").toFile()
        try {
            val subdirs = listOf("Download", "Documents", "Pictures", "DCIM")
            for (d in subdirs) {
                File(root, d).mkdirs()
            }
            val rootCanon = root.canonicalFile

            assertEquals(rootCanon, MobileFileAgent.resolveConfined(root, ""))
            assertEquals(rootCanon, MobileFileAgent.resolveConfined(root, "/"))
            assertEquals(rootCanon, MobileFileAgent.resolveConfined(root, "."))
            assertEquals(rootCanon, MobileFileAgent.resolveConfined(root, "/sdcard"))
            assertEquals(rootCanon, MobileFileAgent.resolveConfined(root, "/storage/emulated/0"))

            for (d in subdirs) {
                val expected = File(rootCanon, d).canonicalFile
                assertEquals(expected, MobileFileAgent.resolveConfined(root, d))
                assertEquals(expected, MobileFileAgent.resolveConfined(root, "/$d"))
                assertEquals(expected, MobileFileAgent.resolveConfined(root, "/sdcard/$d"))
            }

            // Nested non-existent upload target inside Download must also pass
            val nested = MobileFileAgent.resolveConfined(root, "Download/sub/report.pdf")
            assertTrue(nested.path.startsWith(File(rootCanon, "Download").canonicalPath))
        } finally {
            root.deleteRecursively()
        }
    }

    @Test
    fun resolveConfined_blocksTraversalAndAppPrivateDirectories() {
        val root = Files.createTempDirectory("qlink-mobile-root-sec-").toFile()
        try {
            val blocked = listOf(
                "..",
                "../etc/passwd",
                "Download/../../etc",
                "Android/data",
                "Android/data/com.other.app/files",
                "Android/obb/com.game",
                "android/sandbox/secret",
            )
            for (p in blocked) {
                try {
                    MobileFileAgent.resolveConfined(root, p)
                    fail("Expected SecurityException for blocked path: $p")
                } catch (e: SecurityException) {
                    assertTrue(e.message.orEmpty().contains("禁止越权"))
                }
            }
        } finally {
            root.deleteRecursively()
        }
    }

    @Test
    fun httpFileBodyRelayIsDisabledInFavorOfPureP2PQuic() {
        val candidates = listOf(
            File("src/main/java/io/qlink/viewer/MobileFileAgent.kt"),
            File("app/src/main/java/io/qlink/viewer/MobileFileAgent.kt"),
            File("mobile/android/app/src/main/java/io/qlink/viewer/MobileFileAgent.kt"),
        )
        val src = candidates.firstOrNull { it.exists() } ?: candidates.first()
        assertTrue(
            "MobileFileAgent.kt not found (cwd=${File("").absolutePath})",
            src.exists(),
        )
        val content = src.readText()
        assertTrue(
            "MobileFileAgent must never call Aliyun /api/mobile-files/transfer HTTP relay",
            !content.contains("/api/mobile-files/transfer"),
        )
        assertTrue(
            "MobileFileAgent must enable pure P2P QUIC file host",
            content.contains("enableFileHost"),
        )
    }
}
