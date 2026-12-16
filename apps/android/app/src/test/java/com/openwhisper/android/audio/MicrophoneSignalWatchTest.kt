package com.openwhisper.android.audio

import android.media.AudioRecord
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class MicrophoneSignalWatchTest {
    private val events = mutableListOf<String>()
    private val watch = MicrophoneSignalWatch(MicrophoneInput.MIC, canReopen = true, object : MicrophoneSignalActions {
        override fun note(source: MicrophoneInput, result: String) { events += "$source $result" }
        override fun fail(failure: String?) { events += "fail: $failure" }
        override fun notice(message: String) { events += message }
        override fun clearMeter() {}
        override fun signal(source: MicrophoneInput) { events += "$source signal" }
        override fun describeNoSignal() = "No microphone signal"
        override fun openReplacement(source: MicrophoneInput) = true.also { events += "open $source" }
    })

    /** 64 ms reads of digital zeros: the one that completes 1.5 s asks for a check. */
    private fun silentFor1500Ms() {
        repeat(23) { assertFalse(watch.samples(2_048, 0f)) }
        assertTrue(watch.samples(2_048, 0f))
    }

    @Test
    fun aFlatStartTriesSpeechThenRaw() {
        silentFor1500Ms()
        assertTrue(watch.check(2_048, null))
        silentFor1500Ms()
        assertTrue(watch.check(2_048, null))
        assertFalse(watch.samples(2_048, 0.1f))
        assertEquals(
            listOf(
                "MIC silent", "fail: No microphone signal", "No sound yet. Trying the phone microphone…", "open SPEECH",
                "SPEECH silent", "fail: No microphone signal", "open RAW",
                "RAW signal", "fail: null", "RAW restored", "Microphone signal restored. Repeat any missed words.",
            ),
            events,
        )
    }

    @Test
    fun aDisconnectGetsOneReconnect() {
        watch.samples(2_048, 0.1f)
        assertTrue(watch.check(AudioRecord.ERROR_DEAD_OBJECT, null))
        assertFalse(watch.check(AudioRecord.ERROR_DEAD_OBJECT, null))
        assertEquals(listOf("open MIC"), events.filter { it.startsWith("open") })
        assertEquals("Microphone disconnected while recording. Stop and try again.", events.last())
    }

    @Test
    fun aSilentReplacementKeepsTheDisconnectFailureUntilRealSound() {
        watch.samples(2_048, 0.1f)
        assertFalse(watch.emptyRead(0))
        assertFalse(watch.emptyRead(1_499_999_999))
        assertTrue(watch.emptyRead(1_500_000_000))
        assertTrue(watch.check(0, null))
        silentFor1500Ms()
        assertTrue(watch.check(2_048, null))
        assertEquals("fail: Microphone disconnected while recording", events.last { it.startsWith("fail") })
        watch.samples(2_048, 0.1f)
        assertEquals("fail: null", events.last { it.startsWith("fail") })
    }

    @Test
    fun aSilentReplacementAfterADisconnectWarnsOnce() {
        watch.samples(2_048, 0.1f)
        assertTrue(watch.check(AudioRecord.ERROR_DEAD_OBJECT, null))
        silentFor1500Ms()
        assertTrue(watch.check(2_048, null))
        silentFor1500Ms()
        assertTrue(watch.check(2_048, null))
        assertEquals(1, events.count { it == "No microphone signal." })
        assertEquals("fail: Microphone disconnected while recording", events.last { it.startsWith("fail") })
    }
}
