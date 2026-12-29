package io.qlink.viewer

import io.qlink.viewer.remote.formatUnlockFailedMessage
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.security.InvalidKeyException
import java.security.UnrecoverableKeyException
import java.util.Base64
import javax.crypto.SecretKey
import javax.crypto.spec.SecretKeySpec

class SecureCredentialStoreTest {

    private class InMemoryCredentialStorage : CredentialStorage {
        val map = LinkedHashMap<String, String>()
        override fun getString(key: String): String? = map[key]
        override fun putString(key: String, value: String) {
            map[key] = value
        }
        override fun remove(key: String) {
            map.remove(key)
        }
        override fun contains(key: String): Boolean = map.containsKey(key)
        override fun allKeys(): Set<String> = map.keys.toSet()
    }

    private fun testKey(seedByte: Int): SecretKey =
        SecretKeySpec(ByteArray(32) { ((it * 7 + seedByte) and 0xFF).toByte() }, "AES")

    @Test
    fun encryptDecrypt_roundtripsAsciiUnicodeAndLongPasswords() {
        val storage = InMemoryCredentialStorage()
        val store = SecureCredentialStore(storage) { testKey(0x2A) }

        val samples = listOf(
            "123456",
            "P@ssw0rd!#\$%^&*()",
            "中文锁屏密码_2026_🔐",
            "A".repeat(512),
        )
        for (plain in samples) {
            val enc = store.encrypt(plain)
            assertTrue(enc.startsWith(SecureCredentialStore.ENC_PREFIX))
            assertFalse(enc.contains(plain))
            assertEquals(plain, store.decrypt(enc))
        }
    }

    @Test
    fun encrypt_usesRandomizedIvPerEncryption() {
        val store = SecureCredentialStore(InMemoryCredentialStorage()) { testKey(0x11) }
        val c1 = store.encrypt("same-secret-pin")
        val c2 = store.encrypt("same-secret-pin")
        assertNotEquals(c1, c2)
        assertEquals("same-secret-pin", store.decrypt(c1))
        assertEquals("same-secret-pin", store.decrypt(c2))
    }

    @Test
    fun decrypt_rejectsTamperedCiphertextIvPrefixAndWrongKey() {
        val store = SecureCredentialStore(InMemoryCredentialStorage()) { testKey(0x33) }
        val otherStore = SecureCredentialStore(InMemoryCredentialStorage()) { testKey(0x99) }

        val valid = store.encrypt("WinPin2026!")
        assertEquals("WinPin2026!", store.decrypt(valid))
        assertNull(otherStore.decrypt(valid))

        // Missing prefix / malformed base64 / truncated payload
        assertNull(store.decrypt("WinPin2026!"))
        assertNull(store.decrypt("enc_v1:"))
        assertNull(store.decrypt("enc_v1:!!!not-base64!!!"))
        assertNull(store.decrypt("enc_v1:" + Base64.getEncoder().encodeToString(ByteArray(10))))

        val raw = Base64.getDecoder().decode(valid.removePrefix(SecureCredentialStore.ENC_PREFIX))
        // Flip a byte in ciphertext / auth tag
        val tamperedCt = raw.copyOf().apply { this[lastIndex] = (this[lastIndex].toInt() xor 0x01).toByte() }
        assertNull(store.decrypt(SecureCredentialStore.ENC_PREFIX + Base64.getEncoder().encodeToString(tamperedCt)))

        // Flip a byte in IV
        val tamperedIv = raw.copyOf().apply { this[0] = (this[0].toInt() xor 0x80).toByte() }
        assertNull(store.decrypt(SecureCredentialStore.ENC_PREFIX + Base64.getEncoder().encodeToString(tamperedIv)))
    }

    @Test
    fun loadUnlockPassword_migratesLegacyGlobalPlaintextAndDeletesLegacyKey() {
        val storage = InMemoryCredentialStorage()
        storage.putString(SecureCredentialStore.LEGACY_GLOBAL_KEY, "LegacyGlobalPin#1")
        val store = SecureCredentialStore(storage) { testKey(0x44) }

        val loaded = store.loadUnlockPassword(null)
        assertEquals("LegacyGlobalPin#1", loaded)
        assertFalse(storage.contains(SecureCredentialStore.LEGACY_GLOBAL_KEY))
        val storedEnc = storage.getString(SecureCredentialStore.ENC_GLOBAL_KEY)
        assertNotNull(storedEnc)
        assertTrue(storedEnc!!.startsWith(SecureCredentialStore.ENC_PREFIX))
        assertFalse(storedEnc.contains("LegacyGlobalPin#1"))
        assertEquals("LegacyGlobalPin#1", store.loadUnlockPassword(null))
    }

    @Test
    fun loadUnlockPassword_migratesPerDeviceLegacyAndFallsBackToGlobal() {
        val storage = InMemoryCredentialStorage()
        storage.putString(SecureCredentialStore.LEGACY_GLOBAL_KEY, "GlobalPin")
        storage.putString(SecureCredentialStore.deviceLegacyKey("QL-HOST-01"), "Host01Pin")
        val store = SecureCredentialStore(storage) { testKey(0x55) }

        assertEquals("Host01Pin", store.loadUnlockPassword("QL-HOST-01"))
        assertFalse(storage.contains(SecureCredentialStore.deviceLegacyKey("QL-HOST-01")))
        assertTrue(
            storage.getString(SecureCredentialStore.deviceEncryptedKey("QL-HOST-01"))
                .orEmpty()
                .startsWith(SecureCredentialStore.ENC_PREFIX),
        )

        // Unseen device falls back to global password (and migrates global legacy key cleanly)
        assertEquals("GlobalPin", store.loadUnlockPassword("QL-HOST-NEW"))
        assertFalse(storage.contains(SecureCredentialStore.LEGACY_GLOBAL_KEY))
    }

    @Test
    fun saveUnlockPassword_neverLeavesPlaintextAndClearsOnEmpty() {
        val storage = InMemoryCredentialStorage()
        storage.putString(SecureCredentialStore.deviceLegacyKey("QL-HOST-02"), "OldPlain")
        val store = SecureCredentialStore(storage) { testKey(0x66) }

        assertTrue(store.saveUnlockPassword("QL-HOST-02", "NewSecret99"))
        assertFalse(storage.contains(SecureCredentialStore.deviceLegacyKey("QL-HOST-02")))
        assertEquals("NewSecret99", store.loadUnlockPassword("QL-HOST-02"))

        // Saving empty password clears encrypted entry too
        assertTrue(store.saveUnlockPassword("QL-HOST-02", ""))
        assertFalse(storage.contains(SecureCredentialStore.deviceEncryptedKey("QL-HOST-02")))
        assertEquals("", store.loadUnlockPassword("QL-HOST-02"))
    }

    @Test
    fun migrateAllLegacyUnlockPasswords_sweepsGlobalAndAllDevices() {
        val storage = InMemoryCredentialStorage()
        storage.putString("auto_unlock_pwd", "GlobalSecret")
        storage.putString("auto_unlock_pwd_QL-A", "SecretA")
        storage.putString("auto_unlock_pwd_QL-B", "SecretB")
        storage.putString("unrelated_pref", "keep-me")
        val store = SecureCredentialStore(storage) { testKey(0x77) }

        val count = store.migrateAllLegacyUnlockPasswords()
        assertEquals(3, count)
        assertFalse(storage.contains("auto_unlock_pwd"))
        assertFalse(storage.contains("auto_unlock_pwd_QL-A"))
        assertFalse(storage.contains("auto_unlock_pwd_QL-B"))
        assertTrue(storage.contains(SecureCredentialStore.ENC_GLOBAL_KEY))
        assertEquals("keep-me", storage.getString("unrelated_pref"))
        assertEquals("GlobalSecret", store.loadUnlockPassword(null))
        assertEquals("SecretA", store.loadUnlockPassword("QL-A"))
        assertEquals("SecretB", store.loadUnlockPassword("QL-B"))

        // Second sweep (2nd app launch) must be a no-op and never misclassify ENC_GLOBAL_KEY as device "enc"
        val secondCount = store.migrateAllLegacyUnlockPasswords()
        assertEquals(0, secondCount)
        assertTrue(storage.contains(SecureCredentialStore.ENC_GLOBAL_KEY))
        assertFalse(storage.contains("auto_unlock_pwd_enc_enc"))
        assertEquals("GlobalSecret", store.loadUnlockPassword(null))
        assertEquals("SecretA", store.loadUnlockPassword("QL-A"))
        assertEquals("SecretB", store.loadUnlockPassword("QL-B"))
    }

    @Test
    fun encrypt_recoversOnceOnInvalidOrUnrecoverableKey() {
        val storage = InMemoryCredentialStorage()
        var resetCount = 0
        var activeKey: SecretKey? = null
        val storeInvalid = SecureCredentialStore(
            storage = storage,
            keyProvider = {
                activeKey ?: throw InvalidKeyException("Simulated KeyPermanentlyInvalidatedException")
            },
            onKeyInvalidated = {
                resetCount++
                activeKey = testKey(0x88)
            },
        )
        val enc1 = storeInvalid.encrypt("RecoveredPin1")
        assertEquals(1, resetCount)
        assertEquals("RecoveredPin1", storeInvalid.decrypt(enc1))

        var unrecovResetCount = 0
        var activeKey2: SecretKey? = null
        val storeUnrecov = SecureCredentialStore(
            storage = storage,
            keyProvider = {
                activeKey2 ?: throw UnrecoverableKeyException("Simulated corrupted keystore entry")
            },
            onKeyInvalidated = {
                unrecovResetCount++
                activeKey2 = testKey(0x89)
            },
        )
        val enc2 = storeUnrecov.encrypt("RecoveredPin2")
        assertEquals(1, unrecovResetCount)
        assertEquals("RecoveredPin2", storeUnrecov.decrypt(enc2))
    }

    @Test
    fun migrateAllLegacyUnlockPasswords_preservesLegacyKeyWhenEncryptionFails() {
        val storage = InMemoryCredentialStorage()
        storage.putString(SecureCredentialStore.LEGACY_GLOBAL_KEY, "DoNotLoseMe")
        val failingStore = SecureCredentialStore(storage) {
            throw InvalidKeyException("Keystore unavailable")
        }

        val migrated = failingStore.migrateAllLegacyUnlockPasswords()
        assertEquals(0, migrated)
        assertTrue(storage.contains(SecureCredentialStore.LEGACY_GLOBAL_KEY))
        assertEquals("DoNotLoseMe", storage.getString(SecureCredentialStore.LEGACY_GLOBAL_KEY))
        assertFalse(storage.contains(SecureCredentialStore.ENC_GLOBAL_KEY))
    }

    @Test
    fun formatUnlockFailedMessage_localizesKnownAndFallbackReasons() {
        assertTrue(formatUnlockFailedMessage("SECURE_DESKTOP_PRIVILEGE_REQUIRED").contains("QlinkHostService"))
        assertTrue(formatUnlockFailedMessage("UNLOCK_STILL_LOCKED").contains("密码或 PIN"))
        assertTrue(formatUnlockFailedMessage("UNLOCK_DESKTOP_ATTACH_FAILED").contains("安全桌面"))
        assertTrue(formatUnlockFailedMessage("").contains("手动输入密码"))
        assertEquals("自动解锁失败：CUSTOM_ERR", formatUnlockFailedMessage("CUSTOM_ERR"))
    }
}
