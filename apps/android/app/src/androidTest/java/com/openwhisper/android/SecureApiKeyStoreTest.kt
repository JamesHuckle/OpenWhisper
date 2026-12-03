package com.openwhisper.android

import android.content.Context
import android.content.ContextWrapper
import android.content.SharedPreferences
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import com.openwhisper.android.settings.SecureApiKeyStore
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Before
import org.junit.Test
import org.junit.runner.RunWith

@RunWith(AndroidJUnit4::class)
class SecureApiKeyStoreTest {
    private val context = InstrumentationRegistry.getInstrumentation().targetContext
    private lateinit var store: SecureApiKeyStore

    @Before
    fun resetStore() {
        store = SecureApiKeyStore(context)
        store.clear()
    }

    @Test
    fun roundTripsWithoutPersistingPlaintext() {
        val secret = "sk-instrumentation-secret"
        store.save(secret)

        assertEquals(secret, store.load())
        val rawPreferences = context
            .getSharedPreferences("openwhisper_secrets", 0)
            .all
            .values
            .joinToString()
        assertFalse(rawPreferences.contains(secret))
    }

    @Test
    fun clearRemovesStoredKey() {
        store.save("sk-temporary")
        store.clear()
        assertEquals(null, store.load())
    }

    @Test
    fun clearsAStoredValueThatCanNeverBeDecrypted() {
        val preferences = context.getSharedPreferences("openwhisper_secrets", 0)
        val malformedValues = listOf(
            "v0:AAAA:AAAA",
            "v1:not base64!:AAAA",
            "v1:AAAA:AAAA",
            // A 12-byte IV but fewer bytes than the 16-byte authentication tag.
            "v1:AAAAAAAAAAAAAAAA:AAAA",
            "garbage",
        )
        for (malformed in malformedValues) {
            preferences.edit().putString("api_key_encrypted", malformed).commit()

            assertEquals(null, store.load())
            assertFalse(malformed, preferences.contains("api_key_encrypted"))
        }
    }

    @Test
    fun keepsAKeySavedWhileAnUnreadableOneIsBeingRead() {
        val preferences = context.getSharedPreferences("openwhisper_secrets", 0)
        preferences.edit().putString("api_key_encrypted", "garbage").commit()
        var firstRead = true
        val saveAfterFirstRead = object : SharedPreferences by preferences {
            override fun getString(key: String?, defValue: String?): String? =
                preferences.getString(key, defValue).also {
                    if (firstRead) store.save("sk-new")
                    firstRead = false
                }
        }
        val slowContext = object : ContextWrapper(context) {
            override fun getApplicationContext(): Context = this
            override fun getSharedPreferences(name: String?, mode: Int): SharedPreferences = saveAfterFirstRead
        }

        assertEquals(null, SecureApiKeyStore(slowContext).load())
        assertEquals("sk-new", store.load())
    }
}
