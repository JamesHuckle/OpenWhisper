package com.openwhisper.android.audio

import android.media.AudioRecord

/** What a [MicrophoneSignalWatch] asks of the recording that reads the microphone. */
internal interface MicrophoneSignalActions {
    /** Adds how [source] behaved to the recovery details saved with the recording. */
    fun note(source: MicrophoneInput, result: String)

    /** Sets the failure a stop reports, or clears it with null. */
    fun fail(failure: String?)
    fun notice(message: String)
    fun clearMeter()

    /** [source] gave its first sound, or the first since it replaced a microphone. */
    fun signal(source: MicrophoneInput)
    fun describeNoSignal(): String

    /** Replaces the microphone with [source]: false once the recording has ended, throws if it cannot start. */
    fun openReplacement(source: MicrophoneInput): Boolean
}

/**
 * Decides, from each read, when the microphone has gone flat or disconnected
 * and what to try next. It holds no Android objects: the recording's read
 * thread reads and saves the audio, and acts through [actions].
 */
internal class MicrophoneSignalWatch(
    initialInput: MicrophoneInput,
    private val canReopen: Boolean,
    private val actions: MicrophoneSignalActions,
) {
    private var source = initialInput
    private val alternatives = listOf(MicrophoneInput.SPEECH, MicrophoneInput.RAW, MicrophoneInput.MIC)
        .filterNot { it == initialInput }.iterator()
    private var reopens = 0
    private var retriedDisconnect = false
    private var silentBytes = 0L
    private var emptySince: Long? = null
    private var heardSound = false
    private var warning: String? = null
    private var reconnecting = false

    /** [count] bytes at [level] were saved: true once they end 1.5 s of digital silence. */
    fun samples(count: Int, level: Float): Boolean {
        emptySince = null
        if (level > 0f) {
            if (!heardSound || reconnecting) actions.signal(source)
            heardSound = true
            silentBytes = 0
            actions.fail(null)
            if (warning != null || reconnecting) {
                if (reconnecting) actions.note(source, "restored")
                actions.notice("Microphone signal restored. Repeat any missed words.")
            }
            reconnecting = false
            warning = null
            return false
        }
        silentBytes += count
        if (silentBytes < SILENT_BYTES) return false
        silentBytes = 0
        return true
    }

    /** A read returned nothing at [now] (nanoseconds): true once reads have been empty for 1.5 s. */
    fun emptyRead(now: Long): Boolean {
        val since = emptySince ?: now.also { emptySince = it }
        if (now - since < EMPTY_READ_NANOS) return false
        emptySince = null
        return true
    }

    /**
     * Acts on a microphone that stayed quiet ([count] >= 0, with Android's
     * [mute] reason if any) or failed to read ([count] < 0). False ends reading.
     */
    fun check(count: Int, mute: String?): Boolean {
        val disconnected = count == AudioRecord.ERROR_DEAD_OBJECT || (count == 0 && mute == null)
        val flat = count > 0 && !heardSound && mute == null
        if (canReopen && reopens < 2 && (flat || disconnected && !retriedDisconnect)) return replace(flat)
        if (count < 0) {
            val failure = audioReadFailure(count, true)
            actions.fail(failure)
            actions.clearMeter()
            actions.notice("$failure. Stop and try again.")
            return false
        }
        // Keep checking a policy mute. Once it clears, a route that
        // remains flat can still be recovered without a new dictation. A
        // replacement that stays silent after a disconnect is still warned of.
        if (heardSound && !reconnecting && count > 0 && mute == null) return true
        val message = mute ?: actions.describeNoSignal()
        if (message != warning) {
            if (warning == null && !heardSound) actions.note(source, "silent")
            if (!heardSound) actions.fail(message)
            actions.clearMeter()
            actions.notice("$message.")
            warning = message
        }
        return true
    }

    /** Tries the next input for a [flat] one, or the same input again after a disconnect. */
    private fun replace(flat: Boolean): Boolean {
        if (flat) {
            actions.note(source, "silent")
            actions.fail("No microphone signal")
        } else {
            retriedDisconnect = true
            // Cleared only once the replacement gives real sound, so a
            // silent replacement never saves a partial dictation as whole.
            actions.fail("Microphone disconnected while recording")
        }
        actions.clearMeter()
        if (!reconnecting) actions.notice(
            if (flat) "No sound yet. Trying the phone microphone…" else "Microphone disconnected. Reconnecting…",
        )
        while (true) {
            if (flat) source = alternatives.next()
            reopens++
            try {
                if (!actions.openReplacement(source)) return false
                reconnecting = true
                silentBytes = 0
                emptySince = null
                warning = null
                return true
            } catch (error: Exception) {
                if (flat) actions.note(source, "unavailable")
                if (!flat || reopens >= 2 || error is SecurityException) {
                    actions.fail("Microphone could not reconnect")
                    actions.notice("Microphone could not reconnect. Stop and try again.")
                    return false
                }
            }
        }
    }

    private companion object {
        // 1.5 s of exact digital zeros, never a threshold on quiet speech.
        const val SILENT_BYTES = SAMPLE_RATE * 3
        const val EMPTY_READ_NANOS = 1_500_000_000L
    }
}
