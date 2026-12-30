package com.openwhisper.android.settings

import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyPermanentlyInvalidatedException
import android.security.keystore.KeyProperties
import android.util.Base64
import android.util.Log
import java.security.KeyStore
import javax.crypto.AEADBadTagException
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

/** One API key, encrypted by Android's Keystore; [entry] names which one. */
class SecureApiKeyStore(context: Context, private val entry: String = OPENAI) {
    private val preferences = context.applicationContext.getSharedPreferences(PREFERENCES, 0)

    fun save(apiKey: String) {
        val normalized = apiKey.trim()
        if (normalized.isEmpty()) {
            clear()
            return
        }
        val cipher = Cipher.getInstance(TRANSFORMATION)
        cipher.init(Cipher.ENCRYPT_MODE, getOrCreateKey())
        val encrypted = cipher.doFinal(normalized.encodeToByteArray())
        val encoded = listOf(
            VERSION,
            Base64.encodeToString(cipher.iv, Base64.NO_WRAP),
            Base64.encodeToString(encrypted, Base64.NO_WRAP),
        ).joinToString(":")
        synchronized(preferences) { preferences.edit().putString(entry, encoded).apply() }
    }

    /**
     * The saved key, or null when none is saved. A stored value that can never
     * be decrypted (malformed, or its Keystore key gone) is cleared. Any other
     * failure, such as a Keystore service error, keeps it and throws
     * [ApiKeyUnreadableException], so a later read can still succeed.
     */
    fun load(): String? {
        val encoded = preferences.getString(entry, null) ?: return null
        val parts = encoded.split(":", limit = 3)
        val iv: ByteArray
        val encrypted: ByteArray
        try {
            require(parts.size == 3 && parts[0] == VERSION)
            iv = Base64.decode(parts[1], Base64.NO_WRAP)
            encrypted = Base64.decode(parts[2], Base64.NO_WRAP)
            require(iv.size == GCM_IV_BYTES)
            // Even an empty key encrypts to a whole authentication tag.
            require(encrypted.size >= GCM_TAG_BITS / 8)
        } catch (error: IllegalArgumentException) {
            return clearUnreadable(encoded, error)
        }
        return try {
            val cipher = Cipher.getInstance(TRANSFORMATION)
            cipher.init(Cipher.DECRYPT_MODE, getOrCreateKey(), GCMParameterSpec(GCM_TAG_BITS, iv))
            cipher.doFinal(encrypted).decodeToString()
        } catch (error: Exception) {
            if (canNeverBeDecrypted(error)) return clearUnreadable(encoded, error)
            Log.w(LOG_TAG, "Saved API key could not be read; keeping it (${error.javaClass.name})")
            throw ApiKeyUnreadableException(error)
        }
    }

    private fun clearUnreadable(encoded: String, error: Exception): String? {
        Log.w(LOG_TAG, "Saved API key can never be decrypted; clearing it (${error.javaClass.name})")
        // A key saved since [encoded] was read stays. Android shares one
        // preferences object between all stores, so this locks out their saves.
        synchronized(preferences) {
            if (preferences.getString(entry, null) == encoded) clear()
        }
        return null
    }

    fun clear() {
        preferences.edit().remove(entry).apply()
    }

    private fun getOrCreateKey(): SecretKey {
        val keyStore = KeyStore.getInstance(KEYSTORE).apply { load(null) }
        (keyStore.getKey(KEY_ALIAS, null) as? SecretKey)?.let { return it }
        val generator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, KEYSTORE)
        generator.init(
            KeyGenParameterSpec.Builder(
                KEY_ALIAS,
                KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT,
            )
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setKeySize(256)
                .build(),
        )
        return generator.generateKey()
    }

    companion object {
        const val OPENAI = "api_key_encrypted"
        const val GEMINI = "gemini_api_key_encrypted"
        private const val PREFERENCES = "openwhisper_secrets"
        private const val VERSION = "v1"
        private const val KEYSTORE = "AndroidKeyStore"
        private const val KEY_ALIAS = "openwhisper_api_key_v1"
        private const val TRANSFORMATION = "AES/GCM/NoPadding"
        private const val GCM_IV_BYTES = 12
        private const val GCM_TAG_BITS = 128
        private const val LOG_TAG = "OpenWhisperSecrets"
    }
}

/**
 * True only when [error] proves the saved key can never be decrypted: the
 * ciphertext fails its integrity check (wrong key or corrupt data), or the
 * Keystore key is permanently invalidated. An UnrecoverableKeyException alone
 * is not proof, since Android also wraps Keystore service errors in it, so its
 * causes are checked instead.
 */
internal fun canNeverBeDecrypted(error: Throwable): Boolean =
    generateSequence(error) { it.cause }.any {
        it is AEADBadTagException || it is KeyPermanentlyInvalidatedException
    }

/** The saved API key exists but could not be decrypted just now; it was kept. */
class ApiKeyUnreadableException(cause: Throwable) :
    Exception("The saved API key could not be read just now. Try again.", cause)
