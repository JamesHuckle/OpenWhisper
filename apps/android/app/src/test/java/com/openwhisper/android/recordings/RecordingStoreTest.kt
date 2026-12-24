package com.openwhisper.android.recordings

import com.openwhisper.android.audio.PcmWavInfo
import com.openwhisper.android.audio.WavEncoder
import com.openwhisper.android.audio.pcm16MonoWav
import java.io.ByteArrayInputStream
import java.io.File
import java.io.IOException
import java.io.InputStream
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class RecordingStoreTest {
    @Test
    fun keepsLatestImportsAndEveryRawFileIsReadable() {
        withStore { store ->
            repeat(RecordingStore.RETAIN_COUNT + 2) { index ->
                store.import(
                    name = "clip-$index.mp3",
                    mimeType = "audio/mpeg",
                    extension = "mp3",
                    input = ByteArrayInputStream(byteArrayOf(index.toByte(), 42)),
                )
                Thread.sleep(2)
            }

            val retained = store.list()
            assertEquals(RecordingStore.RETAIN_COUNT, retained.size)
            retained.forEach { recording ->
                assertTrue(store.file(recording).isFile)
                assertTrue(store.file(recording).readBytes().isNotEmpty())
            }
        }
    }

    @Test
    fun aReservedRecordingOutlivesTheLimitUntilReleasedThenGoesAtTheNextCleanup() {
        withRoot { root ->
            // A retry holds the oldest recording while the app screen, through
            // the same store, imports more files.
            val manager = RecordingStore.forDirectory(root)
            val screen = manager
            val oldest = importInto(screen, "oldest.wav")
            manager.reserve(oldest.id)
            manager.reserve(oldest.id)
            val parts = manager.partsFile(oldest.id).apply { writeText("{\"key\":\"k\",\"parts\":[]}") }
            repeat(RecordingStore.RETAIN_COUNT + 2) { index -> importInto(screen, "clip-$index.wav") }

            assertEquals(RecordingStore.RETAIN_COUNT + 1, screen.list().size)
            assertTrue(screen.file(oldest).isFile)
            assertTrue(parts.exists())

            // Held twice, so one release still keeps it.
            manager.release(oldest.id)
            importInto(screen, "one-more.wav")
            assertNotNull(screen.get(oldest.id))

            // Released: kept until the next cleanup, which deletes it.
            manager.finish(oldest.id, "complete", transcript = "Saved after the retry")
            manager.release(oldest.id)
            assertEquals("Saved after the retry", screen.get(oldest.id)?.transcript)
            importInto(screen, "last.wav")
            assertNull(screen.get(oldest.id))
            assertFalse(File(root, oldest.id).exists())
            assertEquals(RecordingStore.RETAIN_COUNT, screen.list().size)
        }
    }

    @Test
    fun aLongCaptureIsNeverDeletedByNewerImports() {
        withRoot { root ->
            val service = RecordingStore.forDirectory(root)
            val screen = service
            val writer = service.beginPcm("Long dictation", 16_000)
            val oneSecond = ByteArray(32_000) { (it % 97).toByte() }
            writer.write(oneSecond, oneSecond.size)
            repeat(RecordingStore.RETAIN_COUNT + 1) { index -> importInto(screen, "clip-$index.wav") }
            writer.write(oneSecond, oneSecond.size)

            val recording = writer.finish("saved")
            assertTrue(service.file(recording).isFile)
            assertEquals(44L + 2 * oneSecond.size, service.get(recording.id)?.bytes)

            // Finished, it is no longer held: the next cleanup deletes it.
            importInto(screen, "last.wav")
            assertNull(service.get(recording.id))
        }
    }

    @Test
    fun aCaptureStartsWithoutReadingAnyDetailsAndItsFinishRestoresTheLimit() {
        withRoot { root ->
            val reads = mutableListOf<String>()
            val store = RecordingStore.forDirectory(root) { id -> reads += id }
            val oldest = importInto(store, "oldest.wav")
            repeat(RecordingStore.RETAIN_COUNT - 1) { index -> importInto(store, "clip-$index.wav") }
            Thread.sleep(2)

            reads.clear()
            val writer = store.beginPcm("Dictation", 16_000)
            assertEquals(emptyList<String>(), reads)
            assertEquals(RecordingStore.RETAIN_COUNT + 1, store.list().size)

            val oneSecond = ByteArray(32_000)
            writer.write(oneSecond, oneSecond.size)
            val recording = writer.finish("saved")
            val retained = store.list()
            assertEquals(RecordingStore.RETAIN_COUNT, retained.size)
            assertEquals(recording.id, retained.first().id)
            assertNull(store.get(oldest.id))
        }
    }

    @Test
    fun aCaptureWhoseMicrophoneNeverStartedLeavesNoRecordingAndPrunesNone() {
        withRoot { root ->
            val store = RecordingStore.forDirectory(root)
            val saved = List(RecordingStore.RETAIN_COUNT) { index -> importInto(store, "clip-$index.wav") }
            Thread.sleep(2)

            store.beginPcm("Dictation", 16_000).discard()

            assertEquals(saved.map { it.id }.toSet(), store.list().map { it.id }.toSet())
            assertEquals(RecordingStore.RETAIN_COUNT, root.listFiles()!!.size)
        }
    }

    @Test
    fun aCleanupWhileTheMicrophoneStartsKeepsEverySavedRecordingIfItFails() {
        withRoot { root ->
            val store = RecordingStore.forDirectory(root)
            val saved = List(RecordingStore.RETAIN_COUNT) { index -> importInto(store, "clip-$index.wav") }
            Thread.sleep(2)

            val writer = store.beginPcm("Dictation", 16_000)
            // A transcription finishes while the microphone is still starting.
            store.finish(saved.last().id, "complete", transcript = "Hello.")
            writer.discard()

            assertEquals(saved.map { it.id }.toSet(), store.list().map { it.id }.toSet())
        }
    }

    @Test
    fun atTheLimitAStatusUpdateReadsOnlyItsOwnRecordingAndAnImportReadsNone() {
        withRoot { root ->
            val reads = mutableListOf<String>()
            val store = RecordingStore.forDirectory(root) { id -> reads += id }
            repeat(RecordingStore.RETAIN_COUNT - 1) { index -> importInto(store, "clip-$index.wav") }
            reads.clear()
            val tenth = importInto(store, "tenth.wav")
            assertEquals(emptyList<String>(), reads)

            store.finish(tenth.id, "complete", transcript = "Hello.")
            assertEquals(listOf(tenth.id), reads)
            reads.clear()
            assertEquals("transcribing", store.startTranscription(tenth.id)?.status)
            assertEquals(listOf(tenth.id), reads)

            // One past the limit, cleanup reads every recording and deletes the oldest.
            reads.clear()
            val eleventh = importInto(store, "eleventh.wav")
            assertEquals(RecordingStore.RETAIN_COUNT + 1, reads.size)
            assertEquals(RecordingStore.RETAIN_COUNT, store.list().size)
            assertNotNull(store.get(eleventh.id))
        }
    }

    @Test
    fun activePcmRecordingIsCheckpointedAsPlayableWav() {
        withStore { store ->
            val writer = store.beginPcm("Long recording", 16_000)
            val pcm = ByteArray(32_000) { (it % 127).toByte() }
            writer.write(pcm, pcm.size)
            val recording = writer.finish("saved")
            // The details it returns are the ones it saved.
            assertEquals(store.get(recording.id), recording)
            assertEquals("saved", recording.status)

            val wav = store.file(recording).readBytes()
            assertEquals("RIFF", wav.copyOfRange(0, 4).decodeToString())
            assertEquals("WAVE", wav.copyOfRange(8, 12).decodeToString())
            assertArrayEquals(pcm, wav.copyOfRange(44, wav.size))
            assertEquals(44L + pcm.size, store.get(recording.id)?.bytes)
        }
    }

    @Test
    fun retranscriptionStatusUpdatesKeepTheOriginalRawFile() {
        withStore { store ->
            val stored = store.import(
                name = "retry.wav",
                mimeType = "audio/wav",
                extension = "wav",
                input = ByteArrayInputStream(byteArrayOf(1, 2, 3, 4)),
            )
            val original = store.file(stored).readBytes()

            store.finish(stored.id, "transcribing")
            store.finish(stored.id, "complete", transcript = "Retried transcript")

            assertArrayEquals(original, store.file(stored).readBytes())
            assertEquals("complete", store.get(stored.id)?.status)
            assertEquals("Retried transcript", store.get(stored.id)?.transcript)
        }
    }

    @Test
    fun startingOrFailingARetryKeepsTheSavedTranscript() {
        withStore { store ->
            val stored = store.import(
                name = "saved.wav",
                mimeType = "audio/wav",
                extension = "wav",
                input = ByteArrayInputStream(byteArrayOf(1, 2, 3, 4)),
            )
            store.finish(stored.id, "complete", transcript = "Original transcript")

            assertEquals("Original transcript", store.startTranscription(stored.id)?.transcript)
            assertEquals("Original transcript", store.finish(stored.id, "failed", error = "Network")?.transcript)
            assertEquals("Original transcript", store.finish(stored.id, "cancelled")?.transcript)
            assertEquals("Original transcript", store.get(stored.id)?.transcript)
        }
    }

    @Test
    fun savedPartsAreKeptForARetryAndRemovedOnceComplete() {
        withStore { store ->
            val stored = store.import(
                name = "long.wav",
                mimeType = "audio/wav",
                extension = "wav",
                input = ByteArrayInputStream(byteArrayOf(1, 2, 3, 4)),
            )
            val parts = store.partsFile(stored.id)
            assertEquals(File(store.file(stored).parentFile, "parts.json"), parts)
            parts.writeText("{\"key\":\"k\",\"parts\":[]}")

            listOf("failed", "cancelled", "transcribing").forEach { status ->
                store.finish(stored.id, status, error = "Network")
                assertTrue("$status keeps the finished parts for a retry", parts.exists())
            }
            store.finish(stored.id, "complete", transcript = "Hello.")
            assertFalse(parts.exists())
            assertEquals("Hello.", store.get(stored.id)?.transcript)
        }
    }

    @Test
    fun aHalfWrittenSaveLeftByACrashIsIgnored() {
        withStore { store ->
            val stored = store.import(
                name = "memo.wav",
                mimeType = "audio/wav",
                extension = "wav",
                input = ByteArrayInputStream(byteArrayOf(1, 2, 3, 4)),
            )
            val directory = store.file(stored).parentFile!!
            File(directory, "metadata.json.new").writeText("{\"id\": \"half wri")

            assertEquals("saved", store.get(stored.id)?.status)
            store.finish(stored.id, "complete", transcript = "Hello")
            assertEquals("Hello", store.get(stored.id)?.transcript)
            assertTrue(File(directory, "metadata.json").readText().contains("\"transcript\": \"Hello\""))
        }
    }

    @Test
    fun recordingCheckpointsNeverReadOrRewriteAnyDetails() {
        withRoot { root ->
            val reads = mutableListOf<String>()
            val store = RecordingStore.forDirectory(root) { id -> synchronized(reads) { reads += id } }
            val longText = "words ".repeat(20_000)
            val saved = List(5) { index ->
                val stored = store.import(
                    name = "clip-$index.wav",
                    mimeType = "audio/wav",
                    extension = "wav",
                    input = ByteArrayInputStream(byteArrayOf(1, 2, 3, 4)),
                )
                store.finish(stored.id, "complete", transcript = "$index $longText")
                stored.id
            }
            val writer = store.beginPcm("Live recording", 16_000)
            val active = store.list().first { it.status == "recording" }
            val details = File(root, "${active.id}/metadata.json")
            val savedDetails = details.readText()
            assertTrue(details.setLastModified(1_000_000))

            reads.clear()
            val oneSecond = ByteArray(32_000)
            repeat(5) { writer.write(oneSecond, oneSecond.size) }

            assertEquals(emptyList<String>(), reads)
            assertEquals(1_000_000L, details.lastModified())
            assertEquals(savedDetails, details.readText())
            assertEquals(active.copy(bytes = 44L + 5 * 32_000), store.get(active.id))
            saved.forEachIndexed { index, id ->
                assertEquals("$index $longText", store.get(id)?.transcript)
            }
            writer.finish("saved")
            assertEquals(44L + 5 * 32_000, store.get(active.id)?.bytes)
        }
    }

    @Test
    fun theShownSizeOfALiveRecordingGrowsAndOneLeftOpenStaysReadable() {
        withStore { store ->
            val writer = store.beginPcm("Left open", 16_000)
            val id = store.list().single().id
            assertEquals(44L, store.get(id)?.bytes)

            val oneSecond = ByteArray(32_000) { (it % 101).toByte() }
            writer.write(oneSecond, oneSecond.size)
            assertEquals(44L + 32_000, store.list().single().bytes)
            writer.write(oneSecond, oneSecond.size)
            assertEquals(44L + 64_000, store.list().single().bytes)

            // Half a second more, then the app dies before the next checkpoint
            // or finish: the size shown is what reached the file, and the
            // header still describes the last checkpoint, so it plays.
            writer.write(oneSecond, 16_000)
            val left = store.get(id)!!
            assertEquals("recording", left.status)
            assertEquals(44L + 80_000, left.bytes)
            val wav = store.file(left).readBytes()
            assertEquals("RIFF", wav.copyOfRange(0, 4).decodeToString())
            assertEquals(64_000, littleEndianInt(wav, 40))
            assertArrayEquals(oneSecond, wav.copyOfRange(44, 44 + 32_000))
            writer.finish("cancelled")
        }
    }

    @Test
    fun aCaptureACrashCutShortCountsAllItsWholeSamplesWhenTranscribedAgain() {
        withRoot { root ->
            // 2.5 s and one odd byte reach the file, then the app dies: the
            // header still counts the 2 s of the last checkpoint.
            val writer = RecordingStore.forDirectory(root).beginPcm("Cut short", 16_000)
            val audio = ByteArray(80_001) { (it % 97).toByte() }
            listOf(0..<32_000, 32_000..<64_000, 64_000..<80_001).forEach { piece ->
                writer.write(audio.sliceArray(piece), piece.count())
            }
            // The next process tried it once with that header, and it failed.
            val store = RecordingStore.forDirectory(root)
            val id = store.list().single().id
            store.finish(id, "failed", error = "Network down")
            val file = store.file(store.get(id)!!)
            assertEquals(64_000L, WavEncoder.inspectPcm16Mono(file)?.dataLength)

            store.startTranscription(id)

            val wav = file.readBytes()
            assertEquals(36 + 80_000, littleEndianInt(wav, 4))
            assertEquals(80_000, littleEndianInt(wav, 40))
            assertEquals(PcmWavInfo(16_000, 44, 80_000), WavEncoder.inspectPcm16Mono(file))
            assertArrayEquals(audio, wav.copyOfRange(44, wav.size))
        }
    }

    @Test
    fun transcribingLeavesALiveCaptureAnImportAndAnUpToDateHeaderAsTheyAre() {
        withStore { store ->
            val live = store.beginPcm("Live", 16_000)
            val oneSecond = ByteArray(32_000)
            live.write(oneSecond, oneSecond.size)
            live.write(oneSecond, 16_000)
            val liveId = store.list().single().id
            // An imported WAV whose header counts less than the file holds.
            val imported = store.import(
                name = "short-header.wav",
                mimeType = "audio/wav",
                extension = "wav",
                input = ByteArrayInputStream(pcm16MonoWav(ByteArray(0), 16_000) + oneSecond),
            )
            val finished = store.beginPcm("Finished", 16_000).run {
                write(oneSecond, oneSecond.size)
                finish("saved")
            }
            val files = listOf(liveId, imported.id, finished.id).map { store.file(store.get(it)!!) }
            files.forEach { assertTrue(it.setLastModified(1_000_000)) }
            val before = files.map(File::readBytes)

            listOf(liveId, imported.id, finished.id).forEach { store.startTranscription(it) }

            files.zip(before).forEach { (file, bytes) ->
                assertArrayEquals(bytes, file.readBytes())
                // Untouched, so a retry still matches its saved parts.
                assertEquals(1_000_000L, file.lastModified())
            }
            live.finish("saved")
        }
    }

    @Test
    fun anIdThatIsNotOneRecordingFolderFindsNothing() {
        withRoot { root ->
            val reads = mutableListOf<String>()
            val store = RecordingStore.forDirectory(File(root, "recordings")) { id -> reads += id }
            val stored = store.import(
                name = "memo.wav",
                mimeType = "audio/wav",
                extension = "wav",
                input = ByteArrayInputStream(byteArrayOf(1, 2, 3, 4)),
            )
            File(root, "metadata.json").writeText(File(store.file(stored).parentFile, "metadata.json").readText())
            reads.clear()

            listOf("", ".", "..", "../recordings/${stored.id}", "${stored.id}/..", "a\\b").forEach { id ->
                assertNull("\"$id\" is not a recording", store.get(id))
            }
            assertEquals(emptyList<String>(), reads)
            assertEquals(stored, store.get(stored.id))
        }
    }

    @Test
    fun aSlowImportDoesNotHoldUpADictationOrTheList() {
        withRoot { root ->
            val screen = RecordingStore.forDirectory(root)
            val service = screen
            val reading = CountDownLatch(1)
            val release = CountDownLatch(1)
            val slowInput = object : InputStream() {
                private var sent = false

                override fun read(): Int {
                    reading.countDown()
                    release.await()
                    return if (sent) -1 else 7.also { sent = true }
                }
            }
            var imported: StoredRecording? = null
            val importing = Thread {
                imported = screen.import("slow.wav", "audio/wav", "wav", slowInput)
            }.apply { start() }

            val listed = Executors.newSingleThreadExecutor()
            // Inside the try, so a failed wait still releases the importer.
            try {
                assertTrue(reading.await(5, TimeUnit.SECONDS))
                val recording = listed.submit<StoredRecording> {
                    service.beginPcm("Dictation", 16_000).finish("saved")
                }
                assertNotNull(recording.get(5, TimeUnit.SECONDS))
                assertEquals(1, listed.submit<Int> { service.list().size }.get(5, TimeUnit.SECONDS))
            } finally {
                release.countDown()
                importing.join()
                listed.shutdown()
            }
            assertEquals(2, service.list().size)
            assertNotNull(service.get(imported!!.id))
        }
    }

    @Test
    fun anImportThatFailsHalfwayLeavesNoFolderBehind() {
        withRoot { root ->
            val store = RecordingStore.forDirectory(root)
            val brokenInput = object : InputStream() {
                private var sent = 0

                override fun read(): Int {
                    if (sent == 4096) throw IOException("The document provider went away")
                    sent++
                    return 7
                }
            }

            val failure = runCatching { store.import("broken.wav", "audio/wav", "wav", brokenInput) }

            assertEquals("The document provider went away", failure.exceptionOrNull()?.message)
            assertEquals(emptyList<File>(), root.listFiles().orEmpty().toList())
        }
    }

    @Test
    fun anEmptyImportIsRefusedAndLeavesNoFolderBehind() {
        withRoot { root ->
            val store = RecordingStore.forDirectory(root)

            val failure = runCatching {
                store.import("empty.wav", "audio/wav", "wav", ByteArrayInputStream(ByteArray(0)))
            }

            assertEquals("The selected audio file is empty", failure.exceptionOrNull()?.message)
            assertEquals(emptyList<File>(), root.listFiles().orEmpty().toList())
        }
    }

    @Test
    fun twoThreadsUpdatingTheSameRecordingNeverDamageIt() {
        withRoot { root ->
            val screen = RecordingStore.forDirectory(root)
            val service = screen
            val stored = screen.import(
                name = "shared.wav",
                mimeType = "audio/wav",
                extension = "wav",
                input = ByteArrayInputStream(byteArrayOf(1, 2, 3, 4)),
            )
            val longText = "words ".repeat(2_000)
            val failures = mutableListOf<Throwable>()
            val threads = listOf(screen, service).mapIndexed { index, store ->
                Thread {
                    try {
                        repeat(200) { round ->
                            store.finish(stored.id, "complete", transcript = "$index-$round $longText")
                            assertNotNull("the recording vanished", store.get(stored.id))
                        }
                    } catch (failure: Throwable) {
                        synchronized(failures) { failures += failure }
                    }
                }.apply { start() }
            }
            threads.forEach(Thread::join)

            assertEquals(emptyList<Throwable>(), failures)
            val last = screen.get(stored.id)
            assertNotNull(last)
            assertTrue(last!!.transcript.endsWith(longText))
            assertTrue(last.transcript.startsWith("0-199 ") || last.transcript.startsWith("1-199 "))
        }
    }

    /** Imports a small file, a little later than the last, so the newest is clear. */
    private fun importInto(store: RecordingStore, name: String): StoredRecording {
        Thread.sleep(2)
        return store.import(
            name = name,
            mimeType = "audio/wav",
            extension = "wav",
            input = ByteArrayInputStream(byteArrayOf(1, 2, 3, 4)),
        )
    }

    private fun littleEndianInt(bytes: ByteArray, offset: Int): Int =
        (0 until 4).sumOf { (bytes[offset + it].toInt() and 0xFF) shl (8 * it) }

    private fun withStore(block: (RecordingStore) -> Unit) {
        withRoot { root -> block(RecordingStore.forDirectory(root)) }
    }

    private fun withRoot(block: (File) -> Unit) {
        val root = File(
            System.getProperty("java.io.tmpdir"),
            "openwhisper-recording-store-${System.nanoTime()}",
        )
        try {
            block(root)
        } finally {
            root.deleteRecursively()
        }
    }
}
