package com.openwhisper.android.settings

import android.security.keystore.KeyPermanentlyInvalidatedException
import java.security.KeyStoreException
import java.security.ProviderException
import java.security.UnrecoverableKeyException
import javax.crypto.AEADBadTagException
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/** Which load failures clear the saved API key and which keep it for a retry. */
class CanNeverBeDecryptedTest {
    private fun unrecoverableKey(cause: Throwable? = null): Throwable =
        UnrecoverableKeyException("Failed to obtain information about key").apply { cause?.let(::initCause) }

    @Test
    fun aFailedIntegrityCheckOrInvalidatedKeyClearsTheSavedKey() {
        assertTrue(canNeverBeDecrypted(AEADBadTagException()))
        assertTrue(canNeverBeDecrypted(KeyPermanentlyInvalidatedException()))
        assertTrue(canNeverBeDecrypted(unrecoverableKey(KeyPermanentlyInvalidatedException())))
    }

    @Test
    fun keystoreServiceErrorsKeepTheSavedKey() {
        assertFalse(canNeverBeDecrypted(unrecoverableKey()))
        assertFalse(canNeverBeDecrypted(unrecoverableKey(KeyStoreException("system error"))))
        assertFalse(canNeverBeDecrypted(ProviderException("Keystore operation failed")))
        assertFalse(canNeverBeDecrypted(KeyStoreException("AndroidKeyStore not found")))
    }
}
