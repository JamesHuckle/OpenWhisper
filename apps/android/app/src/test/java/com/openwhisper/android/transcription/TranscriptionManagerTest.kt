package com.openwhisper.android.transcription

import com.openwhisper.android.audio.ActiveRecording
import com.openwhisper.android.audio.PcmRecorder
import com.openwhisper.android.dictation.BufferedDictationBackend
import com.openwhisper.android.dictation.DictationBackend
import com.openwhisper.android.recordings.RecordingStore
import com.openwhisper.android.recordings.StoredRecording
import java.io.ByteArrayInputStream
import java.io.File
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executor
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Test

class TranscriptionManagerTest {
    private val root = File(
        System.getProperty("java.io.tmpdir"),
        "openwhisper-transcriptions-${System.nanoTime()}",
    )
    private val store = RecordingStore.forDirectory(root)
    // As in the app: one thread for dictations, one for imports and retries.
    private val dictationExecutor = Executors.newSingleThreadExecutor()
    private val bulkExecutor = Executors.newSingleThreadExecutor()

    @After
    fun cleanUp() {
        dictationExecutor.shutdownNow()
        bulkExecutor.shutdownNow()
        root.deleteRecursively()
    }

    @Test
    fun recreatingTheScreenDuringAnUploadSendsNoSecondRequest() {
        val client = BlockingClient("Hello from the first screen")
        val manager = manager(newClient = { client }, background = bulkExecutor)
        val recording = imported("memo.mp3")

        // The first screen starts the upload, then Android recreates it.
        val firstScreen = CapturingListener()
        manager.addListener(firstScreen)
        val job = manager.submit(recording, TranscriptionOrigin.BULK, showResultInApp = true)
        assertTrue(client.entered.await(5, TimeUnit.SECONDS))
        manager.removeListener(firstScreen)

        // The new screen attaches and, say, the user taps Transcribe again.
        val secondScreen = CapturingListener()
        manager.addListener(secondScreen)
        assertSame(job, manager.submit(recording, TranscriptionOrigin.BULK, showResultInApp = true))
        client.release.countDown()

        assertTrue(secondScreen.finished.await(5, TimeUnit.SECONDS))
        assertEquals(1, client.requests.get())
        assertEquals(listOf("Hello from the first screen"), secondScreen.transcripts)
        assertTrue(secondScreen.shownInApp)
        assertTrue(firstScreen.transcripts.isEmpty())
        assertEquals("complete", store.get(recording.id)?.status)
        assertEquals("Hello from the first screen", store.get(recording.id)?.transcript)
        assertFalse(recording.id in manager.runningIds())
    }

    @Test
    fun aRetryOfTheOldestRecordingSurvivesNewImportsAndGoesAtTheNextCleanup() {
        val client = BlockingClient("The oldest memo")
        val manager = manager(newClient = { client }, background = bulkExecutor)
        val oldest = imported("oldest.mp3")
        repeat(RecordingStore.RETAIN_COUNT - 1) { index ->
            Thread.sleep(2)
            imported("clip-$index.mp3")
        }

        val listener = CapturingListener()
        manager.addListener(listener)
        manager.submit(oldest, TranscriptionOrigin.BULK, showResultInApp = true)
        assertTrue(client.entered.await(5, TimeUnit.SECONDS))
        val parts = store.partsFile(oldest.id).apply { writeText("{\"key\":\"k\",\"parts\":[]}") }

        // The app screen, through the same store, imports more files while
        // the retry uploads.
        val screen = store
        repeat(3) { index ->
            Thread.sleep(2)
            screen.import("new-$index.mp3", "audio/mpeg", "mp3", ByteArrayInputStream(byteArrayOf(5, 6)))
        }
        assertTrue(store.file(oldest).isFile)
        assertTrue(parts.exists())

        client.release.countDown()
        assertTrue(listener.finished.await(5, TimeUnit.SECONDS))
        assertEquals(listOf("The oldest memo"), listener.transcripts)
        assertEquals("complete", store.get(oldest.id)?.status)
        assertEquals("The oldest memo", store.get(oldest.id)?.transcript)

        // Released once saved: the next cleanup keeps only the newest [RecordingStore.RETAIN_COUNT].
        Thread.sleep(2)
        screen.import("after.mp3", "audio/mpeg", "mp3", ByteArrayInputStream(byteArrayOf(7, 8)))
        assertEquals(null, store.get(oldest.id))
        assertEquals(RecordingStore.RETAIN_COUNT, store.list().size)
    }

    @Test
    fun theSameRecordingFromTheOverlayAndTheAppIsSentOnce() {
        val client = BlockingClient("One upload")
        client.release.countDown()
        val dictationUploads = QueuedRunner()
        val bulkUploads = QueuedRunner()
        val manager = TranscriptionManager(store, { client }, dictationUploads, bulkUploads, Direct)
        val writer = store.beginPcm("Dictation", 16_000)
        val pcm = ByteArray(32_000) { (it % 50).toByte() }
        writer.write(pcm, pcm.size)
        val recording = writer.finish("saved")

        // The overlay finishes a dictation and hands the recording over.
        val dictation = QueuedRunner()
        val overlay = BufferedDictationBackend(
            OneRecording(recording),
            manager,
            dictation,
            Direct,
        )
        val overlayListener = OverlayListener()
        overlay.start(overlayListener)
        overlay.finish()
        dictation.runAll()
        assertTrue(recording.id in manager.runningIds())
        assertEquals("transcribing", store.get(recording.id)?.status)

        // The app screen asks for the same recording before it is sent: it
        // joins the dictation's job, which stays on the dictation thread.
        val app = CapturingListener()
        manager.addListener(app)
        val joined = manager.submit(
            requireNotNull(store.get(recording.id)),
            TranscriptionOrigin.BULK,
            showResultInApp = true,
        )
        assertEquals(TranscriptionOrigin.DICTATION, joined.origin)
        assertTrue(bulkUploads.isEmpty())
        dictationUploads.runAll()

        assertEquals(1, client.requests.get())
        assertEquals("One upload", overlayListener.final)
        assertEquals(listOf("One upload"), app.transcripts)
        assertTrue(app.shownInApp)
        assertEquals("complete", store.get(recording.id)?.status)
    }

    @Test
    fun cancellingOneJobLeavesAnotherRunning() {
        val clients = CopyOnWriteArrayList<BlockingClient>()
        val manager = TranscriptionManager(
            store,
            { BlockingClient("text ${clients.size + 1}").also(clients::add) },
            dictationExecutor,
            bulkExecutor,
            Direct,
        )
        val listener = CapturingListener(expected = 2)
        manager.addListener(listener)
        val first = manager.submit(imported("first.mp3"), TranscriptionOrigin.DICTATION)
        val second = manager.submit(imported("second.mp3"), TranscriptionOrigin.BULK)
        val (firstClient, secondClient) = clients
        assertTrue(firstClient.entered.await(5, TimeUnit.SECONDS))
        assertTrue(secondClient.entered.await(5, TimeUnit.SECONDS))

        first.cancel()
        assertTrue(second.recordingId in manager.runningIds())
        secondClient.release.countDown()

        assertTrue(listener.finished.await(5, TimeUnit.SECONDS))
        assertEquals(1, firstClient.cancels.get())
        assertEquals(0, secondClient.cancels.get())
        assertEquals("cancelled", store.get(first.recordingId)?.status)
        assertEquals("complete", store.get(second.recordingId)?.status)
        assertEquals("text 2", store.get(second.recordingId)?.transcript)
        assertEquals(listOf("text 2"), listener.transcripts)
    }

    @Test
    fun aJobLostWithTheProcessWaitsForTheUserToTapTranscribe() {
        val client = BlockingClient("unused")
        val uploads = QueuedRunner()
        // The earlier process was transcribing this recording when it died.
        val interrupted = imported("long.mp3")
        store.finish(interrupted.id, "transcribing")
        store.partsFile(interrupted.id).writeText("saved parts")
        val manager = manager(newClient = { client }, background = uploads)
        // A job of this process is never marked interrupted.
        val running = manager.submit(imported("new.mp3"), TranscriptionOrigin.BULK)

        manager.recoverInterrupted()

        val recovered = requireNotNull(store.get(interrupted.id))
        assertEquals("failed", recovered.status)
        assertEquals(TranscriptionManager.INTERRUPTED_MESSAGE, recovered.error)
        assertTrue(store.partsFile(interrupted.id).isFile)
        assertFalse(interrupted.id in manager.runningIds())
        assertEquals("transcribing", store.get(running.recordingId)?.status)
        assertEquals(0, client.requests.get())
    }

    @Test
    fun recoveryLeavesARetryThatFinishedAfterTheListWasRead() {
        val retried = imported("retried.mp3")
        store.finish(retried.id, "transcribing")
        // The retry finishes while recovery is between reading the list and
        // looking at this recording: on its second read of the recording.
        val reads = AtomicInteger()
        lateinit var watched: RecordingStore
        watched = RecordingStore.forDirectory(root) { id ->
            if (id == retried.id && reads.incrementAndGet() == 2) {
                watched.finish(retried.id, "complete", transcript = "Finished")
            }
        }
        val manager = TranscriptionManager(
            watched,
            { BlockingClient("unused") },
            QueuedRunner(),
            QueuedRunner(),
            Direct,
        )

        manager.recoverInterrupted()

        val recording = requireNotNull(store.get(retried.id))
        assertEquals("complete", recording.status)
        assertEquals("Finished", recording.transcript)
    }

    @Test
    fun aStatusThatCannotBeSavedStillEndsTheJobAndDeliversItsTranscript() {
        val client = BlockingClient("Paid for")
        val manager = manager(newClient = { client }, background = bulkExecutor)
        val listener = CapturingListener()
        manager.addListener(listener)
        val recording = imported("full-disk.mp3")
        val folder = File(root, recording.id)

        val job = manager.submit(recording, TranscriptionOrigin.BULK)
        assertTrue(client.entered.await(5, TimeUnit.SECONDS))
        // Storage fills while the upload runs: the final status write fails.
        assertTrue(folder.setWritable(false))
        try {
            client.release.countDown()
            assertTrue(listener.finished.await(5, TimeUnit.SECONDS))
        } finally {
            folder.setWritable(true)
        }

        assertEquals(listOf("Paid for"), listener.transcripts)
        assertFalse(job.recordingId in manager.runningIds())
    }

    @Test
    fun aRecordingWhoseStatusCannotBeSavedIsNotLeftRunning() {
        val manager = manager(newClient = { BlockingClient("unused") }, background = QueuedRunner())
        val recording = imported("read-only.mp3")
        val folder = File(root, recording.id)

        assertTrue(folder.setWritable(false))
        val submitted = try {
            runCatching { manager.submit(recording, TranscriptionOrigin.BULK) }
        } finally {
            folder.setWritable(true)
        }

        assertTrue(submitted.isFailure)
        assertFalse(recording.id in manager.runningIds())
    }

    @Test
    fun aRecordingCleanupDeletedSinceTheScreenListedItIsRefusedNotQueued() {
        val uploads = QueuedRunner()
        val manager = manager(newClient = { BlockingClient("unused") }, background = uploads)
        val recording = imported("pruned.mp3")
        assertTrue(File(root, recording.id).deleteRecursively())

        val submitted = runCatching { manager.submit(recording, TranscriptionOrigin.BULK) }

        assertEquals(TranscriptionManager.MISSING_MESSAGE, submitted.exceptionOrNull()?.message)
        assertTrue(uploads.isEmpty())
        assertFalse(recording.id in manager.runningIds())
    }

    @Test
    fun aJobsClientSeesTheCancelBeforeItIsToldToStop() {
        // Between the job marking itself cancelled and calling the client's
        // cancel, the client's upload thread must already see the cancel.
        var seenWhenTold: Boolean? = null
        val manager = manager(
            newClient = { cancelled ->
                object : TranscriptionClient {
                    override fun transcribe(audio: TranscriptionAudio) = "unused"
                    override fun cancel() {
                        seenWhenTold = cancelled.count == 0L
                    }
                }
            },
            background = QueuedRunner(),
        )

        manager.submit(imported("queued.mp3"), TranscriptionOrigin.BULK).cancel()

        assertEquals(true, seenWhenTold)
    }

    @Test
    fun aJobCancelledBeforeItRunsIsNeverSent() {
        val client = BlockingClient("unused")
        val uploads = QueuedRunner()
        val manager = manager(newClient = { client }, background = uploads)
        val listener = CapturingListener()
        manager.addListener(listener)

        val job = manager.submit(imported("queued.mp3"), TranscriptionOrigin.BULK)
        job.cancel()
        uploads.runAll()

        assertEquals(0, client.requests.get())
        assertEquals("cancelled", store.get(job.recordingId)?.status)
        assertEquals(OpenAiHttpTranscriptionClient.CANCELLED_MESSAGE, listener.errors.single())
    }

    @Test
    fun aDictationRunsWhileOneImportUploadsAndAnotherWaits() {
        val longImport = BlockingClient("Long import")
        val queuedImport = BlockingClient("Queued import")
        val dictation = BlockingClient("Short dictation").also { it.release.countDown() }
        val clients = ArrayDeque(listOf(longImport, queuedImport, dictation))
        val manager = TranscriptionManager(
            store,
            { clients.removeFirst() },
            dictationExecutor,
            bulkExecutor,
            Direct,
        )

        // Two imports from the app screen: one uploads, one waits its turn.
        val first = manager.submit(imported("long.mp3"), TranscriptionOrigin.BULK)
        assertTrue(longImport.entered.await(5, TimeUnit.SECONDS))
        val second = manager.submit(imported("queued.mp3"), TranscriptionOrigin.BULK)

        // A keyboard dictation does not wait behind either of them.
        val spoken = manager.submit(imported("dictation.mp3"), TranscriptionOrigin.DICTATION)
        val spokenDone = CountDownLatch(1)
        spoken.onFinished { spokenDone.countDown() }
        assertTrue(spokenDone.await(5, TimeUnit.SECONDS))
        assertEquals("complete", store.get(spoken.recordingId)?.status)
        assertEquals("Short dictation", store.get(spoken.recordingId)?.transcript)
        assertTrue(first.recordingId in manager.runningIds())
        assertEquals(0, queuedImport.requests.get())

        // Cancelling the waiting import leaves the uploading one alone.
        val secondDone = CountDownLatch(1)
        second.onFinished { secondDone.countDown() }
        second.cancel()
        assertTrue(first.recordingId in manager.runningIds())
        longImport.release.countDown()
        assertTrue(secondDone.await(5, TimeUnit.SECONDS))

        assertEquals("complete", store.get(first.recordingId)?.status)
        assertEquals("Long import", store.get(first.recordingId)?.transcript)
        assertEquals(0, longImport.cancels.get())
        assertEquals("cancelled", store.get(second.recordingId)?.status)
        assertEquals(0, queuedImport.requests.get())
        assertEquals("complete", store.get(spoken.recordingId)?.status)
    }

    @Test
    fun aCaptureACrashLeftBeforeItsFirstSecondSendsAllItsAudio() {
        // Half a second reached the file, then the app died before the first
        // checkpoint: the header still counts no audio at all.
        val writer = RecordingStore.forDirectory(root).beginPcm("Cut short", 16_000)
        writer.write(ByteArray(16_000) { 7 }, 16_000)
        val left = store.list().single()
        val sent = CopyOnWriteArrayList<TranscriptionAudio>()
        val client = object : TranscriptionClient {
            override fun transcribe(audio: TranscriptionAudio): String {
                sent += audio
                return "Half a second"
            }

            override fun cancel() = Unit
        }
        val manager = manager(newClient = { client }, background = Direct)

        // A header that cannot be repaired stops the job before it starts.
        val audioFile = store.file(left)
        assertTrue(audioFile.setWritable(false))
        val refused = try {
            runCatching { manager.submit(left, TranscriptionOrigin.BULK) }
        } finally {
            audioFile.setWritable(true)
        }
        assertTrue(refused.isFailure)
        assertFalse(left.id in manager.runningIds())
        assertEquals("recording", store.get(left.id)?.status)

        manager.submit(left, TranscriptionOrigin.BULK)

        assertEquals(16_000L, sent.single().pcmDataLength)
        assertEquals("complete", store.get(left.id)?.status)
        assertEquals("Half a second", store.get(left.id)?.transcript)
    }

    @Test
    fun runningIdsNamesEveryUnfinishedJobAtOneMoment() {
        val uploads = QueuedRunner()
        val client = BlockingClient("text").also { it.release.countDown() }
        val manager = manager(newClient = { client }, background = uploads)
        assertEquals(emptySet<String>(), manager.runningIds())

        val first = imported("first.mp3")
        val second = imported("second.mp3")
        imported("untouched.mp3")
        manager.submit(first, TranscriptionOrigin.BULK)
        manager.submit(second, TranscriptionOrigin.DICTATION)
        val whileRunning = manager.runningIds()
        assertEquals(setOf(first.id, second.id), whileRunning)

        uploads.runAll()
        assertEquals(emptySet<String>(), manager.runningIds())
        // A snapshot: the screen reads it while jobs go on ending.
        assertEquals(setOf(first.id, second.id), whileRunning)
    }

    /** A manager that runs dictations and bulk jobs on [background] alike. */
    private fun manager(
        newClient: (CountDownLatch) -> TranscriptionClient,
        background: Executor,
    ) = TranscriptionManager(store, newClient, background, background, Direct)

    private fun imported(name: String): StoredRecording = store.import(
        name = name,
        mimeType = "audio/mpeg",
        extension = "mp3",
        input = ByteArrayInputStream(byteArrayOf(1, 2, 3, 4)),
    )
}

/** Holds each upload until [release], and stops at once when cancelled. */
private class BlockingClient(private val text: String) : TranscriptionClient {
    val requests = AtomicInteger()
    val cancels = AtomicInteger()
    val entered = CountDownLatch(1)
    val release = CountDownLatch(1)
    private val cancelled = CountDownLatch(1)

    override fun transcribe(audio: TranscriptionAudio): String {
        requests.incrementAndGet()
        entered.countDown()
        while (release.count > 0) {
            if (cancelled.await(10, TimeUnit.MILLISECONDS)) {
                throw TranscriptionException(OpenAiHttpTranscriptionClient.CANCELLED_MESSAGE)
            }
        }
        return text
    }

    override fun cancel() {
        cancels.incrementAndGet()
        cancelled.countDown()
    }
}

private class CapturingListener(expected: Int = 1) : TranscriptionManager.Listener {
    val finished = CountDownLatch(expected)
    val transcripts = CopyOnWriteArrayList<String>()
    val errors = CopyOnWriteArrayList<String>()

    @Volatile
    var shownInApp = false

    override fun onFinished(job: TranscriptionJob, result: Result<String>) {
        result.onSuccess { transcripts += it }.onFailure { errors += it.message.orEmpty() }
        shownInApp = job.showResultInApp
        finished.countDown()
    }
}

private class OverlayListener : DictationBackend.Listener {
    var final: String? = null
    var error: String? = null

    override fun onFinal(text: String) {
        final = text
    }

    override fun onError(message: String) {
        error = message
    }
}

private class OneRecording(private val recording: StoredRecording) : PcmRecorder {
    override fun start() = object : ActiveRecording {
        override fun stop(): StoredRecording = recording
        override fun cancel() = Unit
    }
}

private class QueuedRunner : Executor {
    private val tasks = ArrayDeque<Runnable>()

    override fun execute(task: Runnable) {
        tasks.add(task)
    }

    fun runAll() {
        while (tasks.isNotEmpty()) tasks.removeFirst().run()
    }

    fun isEmpty() = tasks.isEmpty()
}

private val Direct = Executor { it.run() }
