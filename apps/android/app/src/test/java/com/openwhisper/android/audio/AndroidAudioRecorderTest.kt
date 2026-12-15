package com.openwhisper.android.audio

import android.media.AudioFormat
import android.media.AudioRecord
import android.media.MediaRecorder
import com.openwhisper.android.recordings.PcmRecordingWriter
import com.openwhisper.android.recordings.RecordingStore
import com.openwhisper.android.recordings.StoredRecording
import com.openwhisper.android.transcription.AudioRules
import java.io.File
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicReference
import kotlin.concurrent.thread
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Assume.assumeTrue
import org.junit.Test

class AndroidAudioRecorderTest {
    @Test
    fun aCachedSourceThatCannotBuildOrStartFallsBackToTheRegularMic() {
        val preference = MicrophonePreference()
        val failed = FakeAudioRecord(stateAfterStart = AudioRecord.RECORDSTATE_STOPPED)
        val tried = mutableListOf<MicrophoneInput>()
        for (fallback in listOf(MicrophoneInput.SPEECH, MicrophoneInput.RAW)) {
            preference.remember(fallback)
            val (source, recorder) = preference.start {
                tried.add(it)
                when (it) {
                    MicrophoneInput.MIC -> FakeAudioRecord()
                    MicrophoneInput.SPEECH -> throw UnsupportedOperationException()
                    MicrophoneInput.RAW -> failed
                }
            }
            assertEquals(MicrophoneInput.MIC, source)
            recorder.release()
        }
        assertEquals(listOf(MicrophoneInput.SPEECH, MicrophoneInput.MIC, MicrophoneInput.RAW, MicrophoneInput.MIC), tried)
        assertEquals(1, failed.releaseCount.get())
    }

    @Test
    fun aShortWarmupDoesNotSwitchTheInput() {
        val input = FakeAudioRecord(bytesRead = 2_048)
        val heard = CountDownLatch(1)
        var windows = 0
        val recording = MicrophoneRecording(
            input, store().beginPcm("A", 16_000), 8_192,
            onAmplitude = { level ->
                if (++windows == 8) input.sample = 120
                if (level > 0f) heard.countDown()
            },
            createReplacement = { error("Switched during a 512 ms warmup") },
        ) {}
        recording.startReading()
        assertTrue(heard.await(5, TimeUnit.SECONDS))
        assertEquals("", recording.stop().microphoneRecovery)
    }

    @Test
    fun aFlatInputReturningFullBuffersSwitchesAndCapturesSpeechInTheSameFile() {
        val store = store()
        val flat = FakeAudioRecord(bytesRead = 2_048)
        val working = FakeAudioRecord(bytesRead = 2_048, sample = 120)
        val tried = mutableListOf<MicrophoneInput>()
        val signalled = mutableListOf<MicrophoneInput>()
        val heard = CountDownLatch(1)
        val recording = MicrophoneRecording(
            flat, store.beginPcm("A", 16_000), 8_192,
            onAmplitude = { if (it > 0) heard.countDown() },
            createReplacement = { tried.add(it); working },
            onSignal = { signalled.add(it) },
        ) {}
        recording.startReading()
        val recovered = heard.await(3, TimeUnit.SECONDS)
        val result = runCatching { recording.stop() }
        assertTrue("Flat input never switched to the working microphone", recovered)
        val saved = result.getOrThrow()
        assertEquals("saved", saved.status)
        assertEquals(1, store.list().size)
        assertEquals(listOf(MicrophoneInput.SPEECH), tried)
        assertEquals(tried, signalled)
        val file = store.file(saved)
        val wav = checkNotNull(WavEncoder.inspectPcm16Mono(file))
        assertNull(AudioRules.noSpeechReason(file, wav.sampleRate, wav.dataOffset, wav.dataLength))
        assertEquals("MIC silent\nSPEECH restored", saved.microphoneRecovery)
        assertEquals(saved.microphoneRecovery, store.finish(saved.id, "complete")?.microphoneRecovery)
        assertEquals(1, flat.releaseCount.get())
        assertEquals(1, working.releaseCount.get())
    }

    @Test
    fun rawInputWorksWhenTheSpeechInputAlsoReturnsZeros() {
        val inputs = mutableListOf<MicrophoneInput>()
        val heard = CountDownLatch(1)
        val recording = MicrophoneRecording(
            FakeAudioRecord(bytesRead = 2_048), store().beginPcm("A", 16_000), 8_192,
            onAmplitude = { if (it > 0) heard.countDown() },
            createReplacement = {
                inputs.add(it)
                FakeAudioRecord(bytesRead = 2_048, sample = if (it == MicrophoneInput.RAW) 120 else 0)
            },
        ) {}
        recording.startReading()
        assertTrue(heard.await(5, TimeUnit.SECONDS))
        val saved = recording.stop()
        assertEquals(listOf(MicrophoneInput.SPEECH, MicrophoneInput.RAW), inputs)
        assertEquals("MIC silent\nSPEECH silent\nRAW restored", saved.microphoneRecovery)
    }

    @Test
    fun skipsARejectedInputAndChecksAgainAfterAndroidLiftsAMute() {
        val checks = AtomicInteger()
        val inputs = mutableListOf<MicrophoneInput>()
        val heard = CountDownLatch(1)
        val recording = MicrophoneRecording(
            FakeAudioRecord(bytesRead = 2_048), store().beginPcm("A", 16_000), 8_192,
            onAmplitude = { if (it > 0) heard.countDown() },
            createReplacement = {
                inputs.add(it)
                if (it == MicrophoneInput.SPEECH) error("unavailable")
                FakeAudioRecord(bytesRead = 2_048, sample = 120)
            },
            muteReason = { if (checks.incrementAndGet() <= 2) "Muted" else null },
        ) {}
        recording.startReading()
        assertTrue(heard.await(5, TimeUnit.SECONDS))
        val saved = recording.stop()
        assertEquals(3, checks.get())
        assertEquals(listOf(MicrophoneInput.SPEECH, MicrophoneInput.RAW), inputs)
        assertTrue(saved.microphoneRecovery.endsWith("SPEECH unavailable\nRAW restored"))
    }

    @Test
    fun noSwitchLoopWhenEverySourceStaysFlat() {
        val inputs = mutableListOf<MicrophoneInput>()
        val warning = CountDownLatch(1)
        val recording = MicrophoneRecording(
            FakeAudioRecord(bytesRead = 2_048), store().beginPcm("A", 16_000), 8_192, null,
            initialInput = MicrophoneInput.SPEECH,
            createReplacement = { inputs.add(it); FakeAudioRecord(bytesRead = 2_048) },
            describeInput = { "communication, phone mic" },
            onNotice = { if (it.startsWith("No microphone signal")) warning.countDown() },
        ) {}
        recording.startReading()
        assertTrue(warning.await(5, TimeUnit.SECONDS))
        val failure = runCatching { recording.stop() }.exceptionOrNull()
        assertEquals(listOf(MicrophoneInput.RAW, MicrophoneInput.MIC), inputs)
        assertTrue(failure?.message.orEmpty().contains("MIC silent (communication, phone mic)"))
    }

    @Test
    fun sustainedDigitalSilenceIsReportedBeforeTranscription() {
        val store = store()
        val microphone = FakeAudioRecord(stopBlocks = false, bytesRead = 2_048)
        val warning = CountDownLatch(1)
        val recording = MicrophoneRecording(
            microphone, store.beginPcm("A", 16_000), 8_192, null,
            onNotice = { warning.countDown() },
        ) {}
        recording.startReading()
        assertTrue(warning.await(5, TimeUnit.SECONDS))
        try {
            recording.stop()
            fail("Digital zeros went through as a successful recording")
        } catch (error: IllegalStateException) {
            assertTrue(error.message.orEmpty().contains("microphone", ignoreCase = true))
        }
        assertEquals("capture_failed", store.list().single().status)
        assertTrue(store.list().single().error.startsWith("No microphone signal"))
    }

    @Test
    fun androidCanUnmuteTheSameInputAndEvenQuietSamplesClearTheWarning() {
        val store = store()
        val microphone = FakeAudioRecord(bytesRead = 2_048)
        val restored = CountDownLatch(1)
        val notices = mutableListOf<String>()
        val attempts = AtomicInteger()
        val recording = MicrophoneRecording(
            microphone, store.beginPcm("A", 16_000), 8_192, null,
            createReplacement = { attempts.incrementAndGet(); FakeAudioRecord() },
            muteReason = { "Android muted the microphone" },
            onNotice = {
                notices.add(it)
                if (notices.size == 1) microphone.sample = 1 else restored.countDown()
            },
        ) {}
        recording.startReading()
        assertTrue(restored.await(5, TimeUnit.SECONDS))
        val saved = recording.stop()
        assertEquals("saved", saved.status)
        assertEquals("", saved.error)
        assertEquals(0, attempts.get())
        assertEquals(2, notices.size)
        assertEquals("Android muted the microphone.", notices.first())
        assertTrue(notices.last().contains("restored"))
        assertTrue(store.file(saved).readBytes().drop(WavEncoder.HEADER_BYTES).contains(1.toByte()))
    }

    @Test
    fun aMuteAfterSpeechDoesNotDiscardTheEarlierSamples() {
        val store = store()
        val input = FakeAudioRecord(bytesRead = 2_048, sample = 5)
        val warning = CountDownLatch(1)
        val recording = MicrophoneRecording(
            input, store.beginPcm("A", 16_000), 8_192,
            onAmplitude = { input.sample = 0 },
            muteReason = { "Android muted the microphone" },
            onNotice = { warning.countDown() },
        ) {}
        recording.startReading()
        assertTrue(warning.await(5, TimeUnit.SECONDS))
        val saved = recording.stop()
        assertEquals("saved", saved.status)
        assertEquals(5, store.file(saved).readBytes()[WavEncoder.HEADER_BYTES].toInt())
    }

    @Test
    fun aFiveSecondPauseAfterSpeechDoesNotWarnOrRestart() {
        val input = FakeAudioRecord(bytesRead = 2_048, sample = 5)
        val resumed = CountDownLatch(1)
        val notices = mutableListOf<String>()
        var windows = 0
        val recording = MicrophoneRecording(
            input, store().beginPcm("A", 16_000), 8_192,
            onAmplitude = { level ->
                // 80 windows of 1,024 samples at 16 kHz span 5.12 seconds.
                windows++
                if (windows == 1) input.sample = 0
                if (windows == 81) input.sample = 5
                if (windows > 81 && level > 0) resumed.countDown()
            },
            createReplacement = { error("Unexpected switch during an ordinary pause") },
            onNotice = { notices.add(it) },
        ) {}
        recording.startReading()
        assertTrue(resumed.await(5, TimeUnit.SECONDS))
        assertEquals("saved", recording.stop().status)
        assertTrue(notices.isEmpty())
    }

    @Test
    fun aReplacementThatDoesNotStartIsReleasedAndTheFailureIsSaved() {
        val store = store()
        val first = FakeAudioRecord(bytesRead = AudioRecord.ERROR_DEAD_OBJECT)
        val second = FakeAudioRecord(stateAfterStart = AudioRecord.RECORDSTATE_STOPPED)
        val recording = MicrophoneRecording(
            first, store.beginPcm("A", 16_000), 8_192, null, createReplacement = { second },
        ) {}
        recording.startReading()
        assertTrue(first.readEntered.await(5, TimeUnit.SECONDS))
        first.reader!!.join(5_000)
        val failure = runCatching { recording.stop() }.exceptionOrNull()
        assertTrue(failure?.message.orEmpty().contains("could not reconnect"))
        assertEquals("Microphone could not reconnect", store.list().single().error)
        assertEquals(1, first.releaseCount.get())
        assertEquals(1, second.releaseCount.get())
    }

    @Test
    fun aDeadInputIsReplacedOnceAndBothSidesOfTheGapAreSaved() {
        val store = store()
        val first = FakeAudioRecord(bytesRead = 2_048, sample = 3)
        val second = FakeAudioRecord(bytesRead = 2_048, sample = 7)
        val resumed = CountDownLatch(1)
        val recording = MicrophoneRecording(
            first, store.beginPcm("A", 16_000), 8_192,
            onAmplitude = { if (it > 0f) first.bytesRead = AudioRecord.ERROR_DEAD_OBJECT },
            createReplacement = { second },
            onNotice = { if (it.contains("restored")) resumed.countDown() },
        ) {}
        recording.startReading()
        assertTrue(resumed.await(5, TimeUnit.SECONDS))
        val saved = recording.stop()
        val bytes = store.file(saved).readBytes()
        assertEquals(3, bytes[WavEncoder.HEADER_BYTES].toInt())
        assertEquals(7, bytes[WavEncoder.HEADER_BYTES + 2_048].toInt())
        assertEquals(1, first.releaseCount.get())
        assertEquals(1, second.startCount.get())
        assertEquals(1, second.releaseCount.get())
    }

    @Test
    fun aSilentReplacementAfterADisconnectFailsTheRecordingAndKeepsItsAudio() {
        val store = store()
        val first = FakeAudioRecord(bytesRead = 2_048, sample = 3)
        val second = FakeAudioRecord(bytesRead = 2_048)
        val recording = MicrophoneRecording(
            first, store.beginPcm("A", 16_000), 8_192,
            onAmplitude = { if (it > 0f) first.bytesRead = AudioRecord.ERROR_DEAD_OBJECT },
            createReplacement = { second },
        ) {}
        recording.startReading()
        assertTrue(second.readEntered.await(5, TimeUnit.SECONDS))
        Thread.sleep(50)
        val failure = runCatching { recording.stop() }.exceptionOrNull()
        assertTrue(failure?.message.orEmpty().contains("disconnected"))
        assertEquals("capture_failed", store.list().single().status)
    }

    @Test
    fun aSecondDisconnectFailsWithoutLooping() {
        val store = store()
        val first = FakeAudioRecord(bytesRead = AudioRecord.ERROR_DEAD_OBJECT)
        val second = FakeAudioRecord(bytesRead = AudioRecord.ERROR_DEAD_OBJECT)
        val recording = MicrophoneRecording(
            first, store.beginPcm("A", 16_000), 8_192, null, createReplacement = { second },
        ) {}
        recording.startReading()
        assertTrue(second.readEntered.await(5, TimeUnit.SECONDS))
        second.reader!!.join(5_000)
        assertFalse(second.reader!!.isAlive)
        val failure = runCatching { recording.stop() }.exceptionOrNull()
        assertTrue(failure?.message.orEmpty().contains("disconnected"))
        assertEquals(1, second.startCount.get())
        assertEquals(1, second.releaseCount.get())
    }

    @Test
    fun sustainedEmptyReadsReopenTheRecorderAndCancelFreesTheReplacement() {
        val first = FakeAudioRecord()
        val second = FakeAudioRecord(bytesRead = 2_048, sample = 1)
        val recording = MicrophoneRecording(
            first, store().beginPcm("A", 16_000), 8_192, null, createReplacement = { second },
        ) {}
        recording.startReading()
        assertTrue(second.readEntered.await(5, TimeUnit.SECONDS))
        recording.cancel()
        assertEquals(1, first.releaseCount.get())
        assertEquals(1, second.releaseCount.get())
    }

    @Test
    fun cancelDuringRebuildNeverStartsTheReplacement() {
        val first = FakeAudioRecord(bytesRead = AudioRecord.ERROR_DEAD_OBJECT)
        val second = FakeAudioRecord()
        val building = CountDownLatch(1)
        val built = CountDownLatch(1)
        val recording = MicrophoneRecording(
            first, store().beginPcm("A", 16_000), 8_192, null,
            createReplacement = {
                building.countDown()
                built.await(5, TimeUnit.SECONDS)
                second
            },
        ) {}
        recording.startReading()
        assertTrue(building.await(5, TimeUnit.SECONDS))
        val cancelling = thread { recording.cancel() }
        awaitState(cancelling, Thread.State.TIMED_WAITING)
        built.countDown()
        cancelling.join(5_000)
        assertFalse(cancelling.isAlive)
        assertEquals(0, second.startCount.get())
        assertEquals(1, first.releaseCount.get())
        assertEquals(1, second.releaseCount.get())
    }

    @Test
    fun aCancelDuringAStopCleansUpOnceAndWaitsForTheMicrophone() {
        val store = store()
        val microphone = FakeAudioRecord(stopBlocks = true)
        val freed = AtomicInteger()
        val recording = MicrophoneRecording(
            microphone,
            store.beginPcm("A", 16_000),
            bufferSize = 8_192,
            onAmplitude = null,
        ) { freed.incrementAndGet() }
        recording.startReading()

        var saved: StoredRecording? = null
        val stopping = thread { saved = recording.stop() }
        assertTrue(microphone.stopEntered.await(5, TimeUnit.SECONDS))
        val cancelling = thread { recording.cancel() }

        // The cancel waits while the stop still holds the microphone.
        awaitState(cancelling, Thread.State.TIMED_WAITING)
        assertEquals(0, freed.get())

        microphone.unblockStop.countDown()
        stopping.join(5_000)
        cancelling.join(5_000)

        assertFalse(cancelling.isAlive)
        assertEquals(1, microphone.releaseCount.get())
        assertEquals(1, freed.get())
        assertEquals("saved", store.get(saved!!.id)?.status)
    }

    @Test
    fun anInterruptedStopStillFreesTheMicrophoneAndSavesTheFile() {
        val store = store()
        // The stuck read returns samples only after the stop has closed the file.
        val microphone = FakeAudioRecord(stopBlocks = false, readBlocks = true, bytesRead = 2_048)
        val freed = AtomicInteger()
        val recording = MicrophoneRecording(microphone, store.beginPcm("A", 16_000), 8_192, null) {
            freed.incrementAndGet()
        }
        recording.startReading()
        assertTrue(microphone.readEntered.await(5, TimeUnit.SECONDS))
        val reader = microphone.reader!!
        val readerFailure = AtomicReference<Throwable?>(null)
        reader.setUncaughtExceptionHandler { _, error -> readerFailure.set(error) }

        var saved: StoredRecording? = null
        var interruptKept = false
        val stopping = thread {
            saved = recording.stop()
            interruptKept = Thread.currentThread().isInterrupted
        }
        // The stop is waiting for the read thread, which is stuck in a read.
        awaitState(stopping, Thread.State.TIMED_WAITING)
        stopping.interrupt()
        stopping.join(5_000)
        microphone.unblockRead.countDown()
        reader.join(5_000)

        assertFalse(stopping.isAlive)
        assertTrue(interruptKept)
        assertFalse(reader.isAlive)
        assertNull(readerFailure.get())
        assertEquals(1, microphone.releaseCount.get())
        assertEquals(1, freed.get())
        assertEquals("saved", store.get(saved!!.id)?.status)
    }

    @Test
    fun aFailedWriteEndsTheRecordingWithoutCrashingTheApp() {
        // Every write to /dev/full fails as a full phone's storage does.
        val fullStorage = File("/dev/full")
        assumeTrue(fullStorage.canWrite())
        // The read is held until the handler is in place, so the failing write cannot run first.
        val microphone = FakeAudioRecord(stopBlocks = false, readBlocks = true, bytesRead = 2_048)
        val freed = AtomicInteger()
        val sink = PcmRecordingWriter(store(), "full", fullStorage, 16_000)
        val recording = MicrophoneRecording(microphone, sink, 8_192, null) { freed.incrementAndGet() }
        recording.startReading()
        assertTrue(microphone.readEntered.await(5, TimeUnit.SECONDS))
        val reader = microphone.reader!!
        val readerFailure = AtomicReference<Throwable?>(null)
        reader.setUncaughtExceptionHandler { _, error -> readerFailure.set(error) }
        microphone.unblockRead.countDown()
        reader.join(5_000)

        assertFalse(reader.isAlive)
        assertNull(readerFailure.get())
        try {
            recording.stop()
            fail("A recording that could not be written was stopped as saved")
        } catch (error: IllegalStateException) {
            // Saving the file fails too, so it must not claim the audio was saved.
            assertEquals("Could not save the rest of the recording. Raw audio could not be saved.", error.message)
        }
        assertEquals(1, microphone.releaseCount.get())
        assertEquals(1, freed.get())
    }

    @Test
    fun aWriteThatFailsDuringAStopIsReportedNotSaved() {
        val fullStorage = File("/dev/full")
        assumeTrue(fullStorage.canWrite())
        // The read returns only once the stop has ended capturing, so its write is the last.
        val microphone = FakeAudioRecord(stopBlocks = false, readBlocks = true, bytesRead = 2_048)
        val sink = PcmRecordingWriter(store(), "full", fullStorage, 16_000)
        val recording = MicrophoneRecording(microphone, sink, 8_192, null) {}
        recording.startReading()
        assertTrue(microphone.readEntered.await(5, TimeUnit.SECONDS))

        val stopFailure = AtomicReference<Throwable?>(null)
        val stopping = thread {
            try {
                recording.stop()
            } catch (error: Throwable) {
                stopFailure.set(error)
            }
        }
        // The stop is waiting for the read thread, which is stuck in a read.
        awaitState(stopping, Thread.State.TIMED_WAITING)
        microphone.unblockRead.countDown()
        stopping.join(5_000)

        assertFalse(stopping.isAlive)
        val failure = stopFailure.get()
        assertTrue("The failed last write was hidden: $failure", failure is IllegalStateException)
        assertEquals("Could not save the rest of the recording. Raw audio could not be saved.", failure!!.message)
    }

    @Test
    fun aCancelledRecordingCannotBeStoppedLater() {
        val store = store()
        val microphone = FakeAudioRecord(stopBlocks = false)
        val freed = AtomicInteger()
        val sink = store.beginPcm("A", 16_000)
        val recording = MicrophoneRecording(microphone, sink, 8_192, null) { freed.incrementAndGet() }
        recording.startReading()

        recording.cancel()
        try {
            recording.stop()
            fail("A cancelled recording was stopped")
        } catch (error: IllegalStateException) {
            assertEquals("Microphone was not recording", error.message)
        }
        recording.cancel()

        assertEquals(1, microphone.releaseCount.get())
        assertEquals(1, freed.get())
        assertEquals("cancelled", store.list().single().status)
    }
}

/** The microphone, with reads that return [bytesRead] and a stop that can be held. */
private class FakeAudioRecord(
    private val stopBlocks: Boolean = false,
    private val readBlocks: Boolean = false,
    var bytesRead: Int = 0,
    var sample: Byte = 0,
    private val stateAfterStart: Int = AudioRecord.RECORDSTATE_RECORDING,
) : AudioRecord(
    MediaRecorder.AudioSource.MIC,
    16_000,
    AudioFormat.CHANNEL_IN_MONO,
    AudioFormat.ENCODING_PCM_16BIT,
    8_192,
) {
    val stopEntered = CountDownLatch(1)
    val unblockStop = CountDownLatch(1)
    val readEntered = CountDownLatch(1)
    val unblockRead = CountDownLatch(1)
    val releaseCount = AtomicInteger()
    val startCount = AtomicInteger()
    @Volatile
    var reader: Thread? = null

    override fun startRecording() {
        startCount.incrementAndGet()
    }

    override fun getRecordingState() = stateAfterStart

    override fun read(audioData: ByteArray, offsetInBytes: Int, sizeInBytes: Int, readMode: Int): Int {
        reader = Thread.currentThread()
        readEntered.countDown()
        if (readBlocks) unblockRead.await(5, TimeUnit.SECONDS)
        Thread.sleep(5)
        audioData[offsetInBytes] = sample
        return bytesRead
    }

    override fun stop() {
        stopEntered.countDown()
        if (stopBlocks) unblockStop.await(5, TimeUnit.SECONDS)
    }

    override fun release() {
        releaseCount.incrementAndGet()
    }
}

private fun store() = RecordingStore.forDirectory(
    File.createTempFile("openwhisper-recorder-", "").apply {
        delete()
        mkdirs()
        deleteOnExit()
    },
)

/** Waits up to 5 s for [thread] to reach [state]. */
private fun awaitState(thread: Thread, state: Thread.State) {
    val deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(5)
    while (thread.state != state && thread.isAlive && System.nanoTime() < deadline) Thread.sleep(5)
    assertEquals(state, thread.state)
}
