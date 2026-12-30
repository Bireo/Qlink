package io.qlink.viewer

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertTrue
import org.junit.Test

class AppUpdaterTest {

    @Test
    fun compareVersionStrings_handlesSemverAndPrefix() {
        assertTrue(AppUpdater.compareVersionStrings("1.1.8", "1.1.7") > 0)
        assertTrue(AppUpdater.compareVersionStrings("v1.2.0", "1.1.9") > 0)
        assertTrue(AppUpdater.compareVersionStrings("1.1.7", "1.1.7") == 0)
        assertTrue(AppUpdater.compareVersionStrings("1.1.6", "1.1.7") < 0)
        assertTrue(AppUpdater.compareVersionStrings("2.0", "1.9.9") > 0)
        assertTrue(AppUpdater.compareVersionStrings("1.1.8-beta.1", "1.1.7") > 0)
        assertTrue(AppUpdater.compareVersionStrings("2.1.2-dev", "2.1.1-dev") > 0)
        assertTrue(AppUpdater.compareVersionStrings("2.1.2-dev2", "2.1.2-dev") > 0)
        assertEquals(0, AppUpdater.compareVersionStrings("2.1.2-dev", "2.1.2-dev"))
        assertTrue(AppUpdater.compareVersionStrings("2.1.2", "2.1.2-dev") > 0)
    }

    @Test
    fun isNewerVersion_respectsEmptyAndEqual() {
        assertFalse(AppUpdater.isNewerVersion("", "1.1.7"))
        assertFalse(AppUpdater.isNewerVersion("1.1.7", "1.1.7"))
        assertFalse(AppUpdater.isNewerVersion("1.1.6", "1.1.7"))
        assertTrue(AppUpdater.isNewerVersion("1.1.8", "1.1.7"))
    }

    @Test
    fun resolveAssetUrl_handlesAbsoluteRelativeAndFallback() {
        assertEquals(
            "https://dl.example.com/app.apk",
            AppUpdater.resolveAssetUrl("https://dl.example.com/app.apk", "https://hub.example.com", "1.2.0"),
        )
        assertEquals(
            "https://github.com/Bireo/Qlink/releases/download/v1.2.0/Qlink.apk",
            AppUpdater.resolveAssetUrl("/downloads/Qlink.apk", "https://hub.example.com/", "1.2.0"),
        )
        assertEquals(
            "https://github.com/Bireo/Qlink/releases/download/v1.2.0/Qlink-Android-1.2.0.apk",
            AppUpdater.resolveAssetUrl("", "https://hub.example.com", "1.2.0"),
        )
    }

    @Test
    fun formatByteSize_formatsReadableUnits() {
        assertEquals("0 B", AppUpdater.formatByteSize(0))
        assertEquals("512 B", AppUpdater.formatByteSize(512))
        assertEquals("10 KB", AppUpdater.formatByteSize(10 * 1024))
        assertNotNull(AppUpdater.formatByteSize(15 * 1024 * 1024))
    }

    @Test
    fun isOfficialGitHubReleaseUrl_acceptsOfficialAndRejectsAliyunAndForeignDomains() {
        assertTrue(
            AppUpdater.isOfficialGitHubReleaseUrl(
                "https://github.com/Bireo/Qlink/releases/download/v2.3.0/Qlink-Android-2.3.0.apk",
            ),
        )
        assertTrue(
            AppUpdater.isOfficialGitHubReleaseUrl(
                "  https://github.com/Bireo/Qlink/releases/latest/download/update-manifest.json  ",
            ),
        )
        assertFalse(AppUpdater.isOfficialGitHubReleaseUrl("http://8.156.41.13/downloads/Qlink-Android-2.3.0.apk"))
        assertFalse(AppUpdater.isOfficialGitHubReleaseUrl("https://qlinkapp.top/downloads/Qlink-Android-2.3.0.apk"))
        assertFalse(AppUpdater.isOfficialGitHubReleaseUrl("https://evil.example.com/https://github.com/Bireo/Qlink/releases/latest"))
        assertFalse(AppUpdater.isOfficialGitHubReleaseUrl("https://github.com/OtherOrg/Qlink/releases/download/v2.3.0/a.apk"))
        assertFalse(AppUpdater.isOfficialGitHubReleaseUrl("https://github.com/Bireo/Qlink.evil.com/releases/a.apk"))
        assertFalse(AppUpdater.isOfficialGitHubReleaseUrl(""))
    }

    @Test
    fun buildMirrorCandidates_expandsOfficialGitHubAndLeavesNonOfficialAlone() {
        val official = "https://github.com/Bireo/Qlink/releases/download/v2.3.0/Qlink-Android-2.3.0.apk"
        val candidates = AppUpdater.buildMirrorCandidates(official)
        assertEquals(1 + AppUpdater.GITHUB_MIRROR_PREFIXES.size, candidates.size)
        assertEquals(official, candidates.first())
        AppUpdater.GITHUB_MIRROR_PREFIXES.forEachIndexed { idx, prefix ->
            assertEquals("$prefix$official", candidates[idx + 1])
        }

        val devUrl = "https://dev.example.com/api/update/dev/Qlink-Dev.apk"
        assertEquals(listOf(devUrl), AppUpdater.buildMirrorCandidates(devUrl))
        assertEquals(emptyList<String>(), AppUpdater.buildMirrorCandidates("   "))
    }

    @Test
    fun rankDownloadRoutes_prefersFastDirectGitHubWithin450Ms() {
        val direct = "https://github.com/Bireo/Qlink/releases/download/v2.3.0/Qlink-Android-2.3.0.apk"
        val m0 = "${AppUpdater.GITHUB_MIRROR_PREFIXES[0]}$direct"
        val m1 = "${AppUpdater.GITHUB_MIRROR_PREFIXES[1]}$direct"
        val m2 = "${AppUpdater.GITHUB_MIRROR_PREFIXES[2]}$direct"

        val rankedFast = AppUpdater.rankDownloadRoutes(
            direct,
            mapOf(direct to 220L, m0 to 120L, m1 to 180L, m2 to null),
        )
        assertEquals(direct, rankedFast.first())
        assertEquals(m0, rankedFast[1])
        assertEquals(m1, rankedFast[2])
        assertEquals(1 + AppUpdater.GITHUB_MIRROR_PREFIXES.size, rankedFast.size)
        assertEquals(rankedFast.size, rankedFast.toSet().size)

        val rankedBoundary = AppUpdater.rankDownloadRoutes(
            direct,
            mapOf(direct to 450L, m0 to 90L),
        )
        assertEquals(direct, rankedBoundary.first())
    }

    @Test
    fun rankDownloadRoutes_promotesFastestDomesticMirrorWhenDirectSlowOrFailed() {
        val direct = "https://github.com/Bireo/Qlink/releases/download/v2.3.0/Qlink-Android-2.3.0.apk"
        val m0 = "${AppUpdater.GITHUB_MIRROR_PREFIXES[0]}$direct"
        val m1 = "${AppUpdater.GITHUB_MIRROR_PREFIXES[1]}$direct"
        val m2 = "${AppUpdater.GITHUB_MIRROR_PREFIXES[2]}$direct"

        // Direct failed (blocked/timeout): fastest mirror wins #1, Direct preserved at fallback tail
        val rankedFailedDirect = AppUpdater.rankDownloadRoutes(
            direct,
            mapOf(direct to null, m0 to 310L, m1 to 140L, m2 to null),
        )
        assertEquals(m1, rankedFailedDirect.first())
        assertEquals(m0, rankedFailedDirect[1])
        assertEquals(direct, rankedFailedDirect.last())
        assertEquals(1 + AppUpdater.GITHUB_MIRROR_PREFIXES.size, rankedFailedDirect.size)
        assertEquals(rankedFailedDirect.size, rankedFailedDirect.toSet().size)

        // Direct slow (> 450ms): fastest domestic mirror wins #1, Direct remains in fallback tail
        val rankedSlowDirect = AppUpdater.rankDownloadRoutes(
            direct,
            mapOf(direct to 1200L, m0 to 260L, m1 to 190L, m2 to null),
        )
        assertEquals(m1, rankedSlowDirect.first())
        assertEquals(m0, rankedSlowDirect[1])
        assertTrue(rankedSlowDirect.indexOf(direct) > 1)
        assertEquals(1 + AppUpdater.GITHUB_MIRROR_PREFIXES.size, rankedSlowDirect.size)
        assertEquals(rankedSlowDirect.size, rankedSlowDirect.toSet().size)
    }

    @Test
    fun isRejectedBinaryContentType_blocksHtmlAndJsonAllowsBinary() {
        assertTrue(AppUpdater.isRejectedBinaryContentType("text/html; charset=utf-8"))
        assertTrue(AppUpdater.isRejectedBinaryContentType("application/json"))
        assertTrue(AppUpdater.isRejectedBinaryContentType("APPLICATION/JSON; charset=UTF-8"))
        assertFalse(AppUpdater.isRejectedBinaryContentType("application/vnd.android.package-archive"))
        assertFalse(AppUpdater.isRejectedBinaryContentType("application/octet-stream"))
        assertFalse(AppUpdater.isRejectedBinaryContentType(null))
    }
    private data class SignedFixture(val root: String, val asset: UpdatePlatformAsset)
    private fun signedAndroidFixture(version: String, channel: String): SignedFixture {
        val keys = java.security.KeyPairGenerator.getInstance("Ed25519").generateKeyPair()
        fun ByteArray.hex() = joinToString("") { "%02x".format(it) }
        val root = keys.public.encoded.takeLast(32).toByteArray().hex()
        val prefix = if (channel == "dev") "Qlink-Dev" else "Qlink"
        val name = "$prefix-Android-$version.apk"
        val sha = "a".repeat(64)
        val min = "2.0.0"
        val signed = "QLINK-UPDATE-V2\n$version\n$name\n$sha\n$min".toByteArray(Charsets.UTF_8)
        val sig = java.security.Signature.getInstance("Ed25519").run { initSign(keys.private); update(signed); sign().hex() }
        return SignedFixture(root, UpdatePlatformAsset(
            url = "https://github.com/Bireo/Qlink/releases/download/v$version/$name", sha256 = sha,
            size = 123456L, minVersion = min, signatureHex = sig))
    }

    @Test
    fun trustedReleaseProof_allowsValidPublisherSignatureAndNormalizesLatest() {
        val f = signedAndroidFixture("2.4.0", "prod")
        val verified = AppUpdater.verifyReleaseProof(f.asset, "2.4.0", "2.3.2", "prod", f.root)
        assertNotNull(verified)
        assertEquals(f.asset.url, verified!!.url)
        val latest = f.asset.copy(url = "https://github.com/Bireo/Qlink/releases/latest/download/Qlink-Android-2.4.0.apk")
        assertEquals(verified, AppUpdater.verifyReleaseProof(latest, "2.4.0", "2.3.2", "prod", f.root))
        val dev = signedAndroidFixture("2.4.0-dev2", "dev")
        assertNotNull(AppUpdater.verifyReleaseProof(dev.asset, "2.4.0-dev2", "2.4.0-dev", "dev", dev.root))
    }

    @Test
    fun trustedReleaseProof_rejectsAbsentRootSignatureDigestAndLength() {
        val f = signedAndroidFixture("2.4.0", "prod")
        fun blocked(a: UpdatePlatformAsset, root: String? = f.root) = AppUpdater.verifyReleaseProof(a, "2.4.0", "2.3.2", "prod", root) == null
        assertTrue(blocked(f.asset, null))
        assertTrue(blocked(f.asset, "b".repeat(64)))
        assertTrue(blocked(f.asset.copy(signatureHex = "")))
        assertTrue(blocked(f.asset.copy(sha256 = "")))
        assertTrue(blocked(f.asset.copy(sha256 = "b".repeat(64))))
        assertTrue(blocked(f.asset.copy(size = 0)))
        assertTrue(blocked(f.asset.copy(size = 9L * 1024 * 1024 * 1024)))
    }

    @Test
    fun trustedReleaseProof_rejectsRollbackChannelFilenameSourceAndMinVersion() {
        val f = signedAndroidFixture("2.4.0", "prod")
        assertTrue(AppUpdater.verifyReleaseProof(f.asset, "2.4.0", "2.4.0", "prod", f.root) == null)
        assertTrue(AppUpdater.verifyReleaseProof(f.asset, "2.4.0", "2.5.0", "prod", f.root) == null)
        assertTrue(AppUpdater.verifyReleaseProof(f.asset, "2.4.0", "2.3.2-dev", "dev", f.root) == null)
        assertTrue(AppUpdater.verifyReleaseProof(f.asset.copy(url = f.asset.url.replace("Android", "iOS")), "2.4.0", "2.3.2", "prod", f.root) == null)
        assertTrue(AppUpdater.verifyReleaseProof(f.asset.copy(url = f.asset.url.replace("Bireo", "Other")), "2.4.0", "2.3.2", "prod", f.root) == null)
        assertTrue(AppUpdater.verifyReleaseProof(f.asset.copy(minVersion = "2.4.0"), "2.4.0", "2.3.2", "prod", f.root) == null)
    }

    @Test
    fun artifactRedirects_onlyApprovedHttpsTransportCanReceiveRequests() {
        val official = "https://github.com/Bireo/Qlink/releases/download/v2.4.0/Qlink-Android-2.4.0.apk"
        assertTrue(AppUpdater.isAllowedArtifactTransport(official))
        assertTrue(AppUpdater.isAllowedArtifactTransport("https://release-assets.githubusercontent.com/path?token=fixture"))
        assertTrue(AppUpdater.isAllowedArtifactTransport("https://ghproxy.net/$official"))
        assertFalse(AppUpdater.isAllowedArtifactTransport("http://github.com/Bireo/Qlink/releases/latest"))
        assertFalse(AppUpdater.isAllowedArtifactTransport("https://github.com/Other/Qlink/releases/latest"))
        assertFalse(AppUpdater.isAllowedArtifactTransport("https://github.com@evil.example/releases/latest"))
        assertFalse(AppUpdater.isAllowedArtifactTransport("https://evil.example/$official"))
        assertFalse(AppUpdater.isAllowedArtifactTransport("https://localhost/artifact.apk"))
    }

}
