package io.qlink.viewer

import android.content.SharedPreferences
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import java.security.InvalidKeyException
import java.security.KeyStore
import java.security.UnrecoverableKeyException
import java.util.Base64
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

interface CredentialStorage {
    fun getString(key: String): String?
    fun putString(key: String, value: String)
    fun remove(key: String)
    fun contains(key: String): Boolean
    fun allKeys(): Set<String>
}

class SharedPreferencesCredentialStorage(
    private val prefs: SharedPreferences,
) : CredentialStorage {
    override fun getString(key: String): String? = prefs.getString(key, null)

    override fun putString(key: String, value: String) {
        prefs.edit().putString(key, value).apply()
    }

    override fun remove(key: String) {
        prefs.edit().remove(key).apply()
    }

    override fun contains(key: String): Boolean = prefs.contains(key)

    override fun allKeys(): Set<String> = prefs.all.keys.toSet()
}

/**
 * Hardware-backed AES-256-GCM credential store using Android Keystore (`AndroidKeyStore`).
 *
 * Wire format: `enc_v1:<base64(12-byte IV || AES-GCM ciphertext + 16-byte auth tag)>`.
 * Automatically migrates legacy plaintext `auto_unlock_pwd*` keys and immediately deletes them.
 */
class SecureCredentialStore(
    private val storage: CredentialStorage,
    private val keyProvider: () -> SecretKey,
    private val onKeyInvalidated: (() -> Unit)?,
) {
    constructor(
        storage: CredentialStorage,
        keyProvider: () -> SecretKey,
    ) : this(storage = storage, keyProvider = keyProvider, onKeyInvalidated = null)

    fun encrypt(plaintext: String): String {
        return try {
            encryptOnce(plaintext)
        } catch (e: InvalidKeyException) {
            val reset = onKeyInvalidated ?: throw e
            reset()
            encryptOnce(plaintext)
        } catch (e: UnrecoverableKeyException) {
            val reset = onKeyInvalidated ?: throw e
            reset()
            encryptOnce(plaintext)
        }
    }

    private fun encryptOnce(plaintext: String): String {
        val cipher = Cipher.getInstance(CIPHER_TRANSFORMATION)
        cipher.init(Cipher.ENCRYPT_MODE, keyProvider())
        val iv = cipher.iv
        require(iv != null && iv.size == GCM_IV_BYTES) {
            "Unexpected AES-GCM IV length: ${iv?.size ?: -1}"
        }
        val ciphertext = cipher.doFinal(plaintext.toByteArray(Charsets.UTF_8))
        val combined = ByteArray(iv.size + ciphertext.size)
        System.arraycopy(iv, 0, combined, 0, iv.size)
        System.arraycopy(ciphertext, 0, combined, iv.size, ciphertext.size)
        return ENC_PREFIX + Base64.getEncoder().encodeToString(combined)
    }

    fun decrypt(encoded: String): String? {
        if (!encoded.startsWith(ENC_PREFIX)) return null
        val payload = encoded.removePrefix(ENC_PREFIX)
        if (payload.isEmpty()) return null
        return runCatching {
            val combined = Base64.getDecoder().decode(payload)
            if (combined.size < GCM_IV_BYTES + GCM_TAG_BYTES) return null
            val iv = combined.copyOfRange(0, GCM_IV_BYTES)
            val ciphertext = combined.copyOfRange(GCM_IV_BYTES, combined.size)
            val cipher = Cipher.getInstance(CIPHER_TRANSFORMATION)
            cipher.init(Cipher.DECRYPT_MODE, keyProvider(), GCMParameterSpec(GCM_TAG_BITS, iv))
            val plainBytes = cipher.doFinal(ciphertext)
            String(plainBytes, Charsets.UTF_8)
        }.getOrNull()
    }

    fun loadUnlockPassword(deviceId: String? = null): String {
        val cleanId = deviceId?.trim().orEmpty()
        if (cleanId.isNotEmpty()) {
            val encKey = deviceEncryptedKey(cleanId)
            val legacyKey = deviceLegacyKey(cleanId)
            migrateSingleKeyIfNeeded(encKey = encKey, legacyKey = legacyKey)
            if (storage.contains(encKey)) {
                return decrypt(storage.getString(encKey).orEmpty()).orEmpty()
            }
        }
        migrateSingleKeyIfNeeded(encKey = ENC_GLOBAL_KEY, legacyKey = LEGACY_GLOBAL_KEY)
        val globalEnc = storage.getString(ENC_GLOBAL_KEY) ?: return ""
        return decrypt(globalEnc).orEmpty()
    }

    fun saveUnlockPassword(deviceId: String? = null, plaintext: String): Boolean {
        val cleanId = deviceId?.trim().orEmpty()
        val encKey = if (cleanId.isNotEmpty()) deviceEncryptedKey(cleanId) else ENC_GLOBAL_KEY
        val legacyKey = if (cleanId.isNotEmpty()) deviceLegacyKey(cleanId) else LEGACY_GLOBAL_KEY
        // Never leave legacy plaintext behind under any circumstance.
        storage.remove(legacyKey)
        if (plaintext.isEmpty()) {
            storage.remove(encKey)
            return true
        }
        return runCatching {
            val encrypted = encrypt(plaintext)
            storage.putString(encKey, encrypted)
        }.isSuccess
    }

    fun migrateAllLegacyUnlockPasswords(): Int {
        var migrated = 0
        for (key in storage.allKeys()) {
            when {
                key == LEGACY_GLOBAL_KEY -> {
                    if (migrateSingleKeyIfNeeded(ENC_GLOBAL_KEY, LEGACY_GLOBAL_KEY)) migrated++
                }
                key == ENC_GLOBAL_KEY -> Unit
                key != ENC_GLOBAL_KEY && key.startsWith(LEGACY_DEVICE_PREFIX) && !key.startsWith(ENC_DEVICE_PREFIX) -> {
                    val devId = key.removePrefix(LEGACY_DEVICE_PREFIX)
                    if (devId.isNotEmpty()) {
                        if (migrateSingleKeyIfNeeded(deviceEncryptedKey(devId), key)) migrated++
                    } else {
                        storage.remove(key)
                        migrated++
                    }
                }
            }
        }
        return migrated
    }

    private fun migrateSingleKeyIfNeeded(encKey: String, legacyKey: String): Boolean {
        if (!storage.contains(legacyKey)) return false
        val legacyValue = storage.getString(legacyKey).orEmpty()
        if (legacyValue.isEmpty() || storage.contains(encKey)) {
            storage.remove(legacyKey)
            return true
        }
        val encrypted = runCatching { encrypt(legacyValue) }.getOrNull() ?: return false
        storage.putString(encKey, encrypted)
        storage.remove(legacyKey)
        return true
    }

    companion object {
        const val ENC_PREFIX = "enc_v1:"
        const val LEGACY_GLOBAL_KEY = "auto_unlock_pwd"
        const val ENC_GLOBAL_KEY = "auto_unlock_pwd_enc"
        const val LEGACY_DEVICE_PREFIX = "auto_unlock_pwd_"
        const val ENC_DEVICE_PREFIX = "auto_unlock_pwd_enc_"

        private const val ANDROID_KEYSTORE = "AndroidKeyStore"
        private const val DEFAULT_KEY_ALIAS = "qlink_unlock_pwd_aes_gcm_v1"
        private const val CIPHER_TRANSFORMATION = "AES/GCM/NoPadding"
        private const val GCM_IV_BYTES = 12
        private const val GCM_TAG_BYTES = 16
        private const val GCM_TAG_BITS = 128

        private val keystoreLock = Any()

        fun deviceLegacyKey(deviceId: String): String = "$LEGACY_DEVICE_PREFIX$deviceId"

        fun deviceEncryptedKey(deviceId: String): String = "$ENC_DEVICE_PREFIX$deviceId"

        fun forSharedPreferences(prefs: SharedPreferences): SecureCredentialStore =
            SecureCredentialStore(
                storage = SharedPreferencesCredentialStorage(prefs),
                keyProvider = { getOrCreateAndroidKeystoreKey(DEFAULT_KEY_ALIAS) },
                onKeyInvalidated = { regenerateAndroidKeystoreKey(DEFAULT_KEY_ALIAS) },
            )

        private fun getOrCreateAndroidKeystoreKey(alias: String): SecretKey = synchronized(keystoreLock) {
            val keyStore = KeyStore.getInstance(ANDROID_KEYSTORE).apply { load(null) }
            val existing = runCatching { keyStore.getKey(alias, null) as? SecretKey }.getOrNull()
            if (existing != null) return@synchronized existing

            if (runCatching { keyStore.containsAlias(alias) }.getOrDefault(false)) {
                runCatching { keyStore.deleteEntry(alias) }
            }
            generateAndroidKeystoreKeyLocked(alias)
        }

        private fun regenerateAndroidKeystoreKey(alias: String): SecretKey = synchronized(keystoreLock) {
            val keyStore = KeyStore.getInstance(ANDROID_KEYSTORE).apply { load(null) }
            if (runCatching { keyStore.containsAlias(alias) }.getOrDefault(false)) {
                runCatching { keyStore.deleteEntry(alias) }
            }
            generateAndroidKeystoreKeyLocked(alias)
        }

        private fun generateAndroidKeystoreKeyLocked(alias: String): SecretKey {
            val keyGen = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, ANDROID_KEYSTORE)
            val spec = KeyGenParameterSpec.Builder(
                alias,
                KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT,
            )
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setKeySize(256)
                .setRandomizedEncryptionRequired(true)
                .build()
            keyGen.init(spec)
            return keyGen.generateKey()
        }
    }
}
