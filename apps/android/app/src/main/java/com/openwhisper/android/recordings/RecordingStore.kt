package com.openwhisper.android.recordings

import android.content.Context
import androidx.core.util.AtomicFile
import com.openwhisper.android.writeAll
import com.openwhisper.android.audio.WavEncoder
import java.io.File
import java.io.InputStream
import java.io.RandomAccessFile
import java.util.UUID
import org.json.JSONObject

data class StoredRecording(
    val id: String,
    val createdAtMs: Long,
    val name: String,
    val source: String,
    val mimeType: String,
    val fileName: String,
    val status: String,
    val bytes: Long,
    val transcript: String,
    val error: String,
    val microphoneRecovery: String = "",
)

/**
 * The saved recordings in one folder. The app makes one store, which the app
 * screen, the accessibility service and the transcriptions share, so one lock
 * guards the folder, and each recording's details are saved with [AtomicFile]:
 * a crash while saving leaves the previous details, never a half-written file.
 *
 * While a long recording is transcribed in parts, each finished part is saved
 * in its [partsFile], so a retry sends only the parts that did not finish. The
 * file goes when the transcription completes or the recording is pruned.
 *
 * While a recording is still being captured its details are written only when
 * it begins and when it finishes, never in between: the size shown for it is
 * read from its audio file instead, so the microphone never waits on this
 * store's lock.
 *
 * Only the newest [RETAIN_COUNT] recordings are kept, except that a recording
 * still in use is never deleted: a capture holds its recording from
 * [beginPcm] until [PcmRecordingWriter.finish], and a transcription holds its
 * recording with [reserve] until [release]. A released recording past the
 * limit goes at the next cleanup, so an import on the app screen never deletes
 * a recording the dictation overlay or a retry is still using.
 *
 * Cleanup runs when an import or a status change is saved, never when a
 * capture begins, so the microphone starts without reading any recording's
 * details. A capture can so hold one recording over the limit until it
 * finishes, and its finish deletes the oldest unreserved one; until then
 * cleanup does not count it, so a capture whose microphone fails to start
 * never costs a saved recording.
 */
class RecordingStore private constructor(
    private val root: File,
    private val onMetadataRead: (String) -> Unit = {},
) {
    constructor(context: Context) : this(File(context.filesDir, "recordings"))

    private val lock = Any()

    /** How many times each recording is reserved (guarded by [lock]). */
    private val reservations = mutableMapOf<String, Int>()

    /**
     * Keeps [id] from being deleted until a matching [release], however many
     * newer recordings arrive. Reservations are counted, so a recording held
     * twice (a new job started just as the last one ends) stays held until
     * both release it.
     */
    fun reserve(id: String) {
        synchronized(lock) {
            reservations[id] = (reservations[id] ?: 0) + 1
        }
    }

    /**
     * Reserves [id] for a transcription and saves its status as
     * "transcribing", in one step under the lock, so cleanup can never delete
     * it in between. Returns its saved details, or null, reserving nothing,
     * if it is gone (deleted by cleanup since the screen listed it, say).
     * A save that fails releases it again.
     *
     * A microphone recording that nothing holds is no longer being captured,
     * but a crash during its capture can have left its audio header, brought
     * up to date only about once a second, counting less audio than the file
     * holds, whatever its status says now: the header is first rewritten to
     * count all of it, as the desktop app does. A header that already matches
     * is left alone.
     */
    fun startTranscription(id: String): StoredRecording? = synchronized(lock) {
        val current = get(id) ?: return null
        if (id !in reservations && current.source == MICROPHONE) {
            WavEncoder.repairPcm16MonoHeader(file(current))
        }
        // Reserved before the status change, whose cleanup could otherwise
        // delete an old recording just as its retry starts.
        reserve(id)
        try {
            saveStatus(current, TRANSCRIBING)
        } catch (failure: Throwable) {
            release(id)
            throw failure
        }
    }

    /** Ends one [reserve]; past the limit, the recording goes at the next cleanup. */
    fun release(id: String) {
        synchronized(lock) {
            val count = reservations[id] ?: return
            if (count > 1) reservations[id] = count - 1 else reservations.remove(id)
        }
    }

    fun beginPcm(name: String, sampleRate: Int): PcmRecordingWriter = synchronized(lock) {
        root.mkdirs()
        val id = UUID.randomUUID().toString()
        val directory = File(root, id).apply { mkdirs() }
        val file = File(directory, "audio.wav")
        RandomAccessFile(file, "rw").use { wav ->
            wav.write(WavEncoder.header(0, sampleRate))
        }
        writeMetadata(
            StoredRecording(
                id = id,
                createdAtMs = System.currentTimeMillis(),
                name = name,
                source = MICROPHONE,
                mimeType = "audio/wav",
                fileName = file.name,
                status = RECORDING,
                bytes = WavEncoder.HEADER_BYTES.toLong(),
                transcript = "",
                error = "",
            ),
        )
        // Held until the writer finishes, so a long capture survives any
        // number of newer imports. No cleanup here: the microphone is waiting.
        reserve(id)
        try {
            PcmRecordingWriter(this, id, file, sampleRate)
        } catch (failure: Throwable) {
            release(id)
            throw failure
        }
    }

    /** Deletes [id], a capture that never started, without pruning any other recording. */
    internal fun discard(id: String) {
        synchronized(lock) {
            File(root, id).deleteRecursively()
            release(id)
        }
    }

    fun import(
        name: String,
        mimeType: String,
        extension: String,
        input: InputStream,
    ): StoredRecording {
        // Copied outside the shared lock, so a slow document provider never
        // holds up a recording or the screen. Until its details are saved the
        // new folder is not listed, so nothing reads or prunes it meanwhile.
        val id = UUID.randomUUID().toString()
        val directory = File(root, id).apply { mkdirs() }
        val safeExtension = extension.lowercase().takeIf { it in SUPPORTED_EXTENSIONS } ?: "audio"
        val file = File(directory, "audio.$safeExtension")
        try {
            input.use { source -> file.outputStream().buffered().use(source::copyTo) }
            check(file.length() > 0) { "The selected audio file is empty" }
        } catch (failure: Throwable) {
            // Never listed or pruned without its details, so removed here.
            directory.deleteRecursively()
            throw failure
        }
        return synchronized(lock) {
            val recording = StoredRecording(
                id = id,
                createdAtMs = System.currentTimeMillis(),
                name = name,
                source = "import",
                mimeType = mimeType,
                fileName = file.name,
                status = "saved",
                bytes = file.length(),
                transcript = "",
                error = "",
            )
            try {
                writeMetadata(recording)
            } catch (failure: Throwable) {
                // Without its details the folder is never listed or pruned.
                directory.deleteRecursively()
                throw failure
            }
            prune()
            recording
        }
    }

    /** Saves [id]'s new status and returns its details, or null if it is gone. */
    fun finish(
        id: String,
        status: String,
        transcript: String? = null,
        error: String = "",
        microphoneRecovery: String? = null,
    ): StoredRecording? = synchronized(lock) {
        saveStatus(get(id) ?: return null, status, transcript, error, microphoneRecovery)
    }

    /** Saves [current]'s new status, then cleans up; called under [lock]. */
    private fun saveStatus(
        current: StoredRecording,
        status: String,
        transcript: String? = null,
        error: String = "",
        microphoneRecovery: String? = null,
    ): StoredRecording {
        val finished = current.copy(
            status = status,
            bytes = file(current).length(),
            transcript = transcript ?: current.transcript,
            error = error,
            microphoneRecovery = microphoneRecovery ?: current.microphoneRecovery,
        )
        writeMetadata(finished)
        // A completed transcription no longer needs its saved parts, so
        // transcribing it again starts fresh.
        if (status == "complete") AtomicFile(partsFile(current.id)).delete()
        prune()
        return finished
    }

    fun list(): List<StoredRecording> = synchronized(lock) { newestFirst(recordingFolders()) }

    /** One recording's details, read from its own folder only. */
    fun get(id: String): StoredRecording? = synchronized(lock) {
        if (!isSafeId(id)) return null
        readMetadata(File(root, id))?.takeIf { it.id == id }
    }

    fun file(recording: StoredRecording): File = File(File(root, recording.id), recording.fileName)

    /** Where the finished parts of this recording's transcription are saved. */
    fun partsFile(id: String): File = File(File(root, id), PARTS_FILE)

    private fun recordingFolders(): List<File> = root.listFiles().orEmpty().filter(File::isDirectory)

    private fun newestFirst(folders: List<File>): List<StoredRecording> =
        folders.mapNotNull(::readMetadata).sortedByDescending(StoredRecording::createdAtMs)

    private fun metadataFile(directory: File) = AtomicFile(File(directory, METADATA_FILE))

    private fun readMetadata(directory: File): StoredRecording? {
        onMetadataRead(directory.name)
        val recording = runCatching {
            parseMetadata(metadataFile(directory).readFully().decodeToString())
        }.getOrNull() ?: return null
        // A recording still being captured (or left so by a crash) has the
        // size of its audio file so far; its details are not kept up to date.
        return if (recording.status == RECORDING) {
            recording.copy(bytes = File(directory, recording.fileName).length())
        } else {
            recording
        }
    }

    /** A recording id names one folder directly inside [root], nothing else. */
    private fun isSafeId(id: String): Boolean =
        id.isNotEmpty() && id != "." && ".." !in id && '/' !in id && '\\' !in id

    private fun writeMetadata(recording: StoredRecording) {
        val directory = File(root, recording.id).apply { mkdirs() }
        val json =
            JSONObject()
                .put("id", recording.id)
                .put("createdAtMs", recording.createdAtMs)
                .put("name", recording.name)
                .put("source", recording.source)
                .put("mimeType", recording.mimeType)
                .put("fileName", recording.fileName)
                .put("status", recording.status)
                .put("bytes", recording.bytes)
                .put("transcript", recording.transcript)
                .put("error", recording.error)
                .put("microphoneRecovery", recording.microphoneRecovery)
                .toString(2)
        metadataFile(directory).writeAll(json.encodeToByteArray())
    }

    private fun parseMetadata(raw: String): StoredRecording {
        val json = JSONObject(raw)
        return StoredRecording(
            id = json.getString("id"),
            createdAtMs = json.getLong("createdAtMs"),
            name = json.getString("name"),
            source = json.getString("source"),
            mimeType = json.getString("mimeType"),
            fileName = json.getString("fileName"),
            status = json.getString("status"),
            bytes = json.optLong("bytes"),
            transcript = json.optString("transcript"),
            error = json.optString("error"),
            microphoneRecovery = json.optString("microphoneRecovery"),
        )
    }

    /**
     * Deletes every recording past the newest [RETAIN_COUNT] that is not
     * reserved. Each recording has its own folder, so with at most
     * [RETAIN_COUNT] folders there is nothing to delete and no details are read.
     * A capture still running is not counted: its microphone may yet fail
     * to start, and its discard must not leave a saved recording deleted.
     */
    private fun prune() {
        val folders = recordingFolders()
        if (folders.size <= RETAIN_COUNT) return
        newestFirst(folders)
            .filterNot { it.status == RECORDING && it.id in reservations }
            .drop(RETAIN_COUNT)
            .filter { it.id !in reservations }
            .forEach { recording ->
                File(root, recording.id).takeIf { it.parentFile == root }?.deleteRecursively()
            }
    }

    companion object {
        const val RETAIN_COUNT = 30
        private const val RECORDING = "recording"
        private const val TRANSCRIBING = "transcribing"
        private const val MICROPHONE = "microphone"
        private const val METADATA_FILE = "metadata.json"
        private const val PARTS_FILE = "parts.json"
        private val SUPPORTED_EXTENSIONS =
            setOf("wav", "mp3", "m4a", "mp4", "mpeg", "mpga", "webm", "ogg")

        /** A store of [root]; [onMetadataRead] hears the id of every recording whose details are read. */
        internal fun forDirectory(
            root: File,
            onMetadataRead: (String) -> Unit = {},
        ): RecordingStore = RecordingStore(root, onMetadataRead)
    }
}

class PcmRecordingWriter internal constructor(
    private val store: RecordingStore,
    private val id: String,
    private val file: File,
    private val sampleRate: Int,
) {
    private val wav = RandomAccessFile(file, "rw").apply {
        seek(WavEncoder.HEADER_BYTES.toLong())
    }
    private var pcmBytes = 0L
    private var bytesSinceCheckpoint = 0L
    private var closed = false

    /** Whether this capture still holds its recording; see [RecordingStore.reserve]. */
    private var reserved = true

    /** The recording's details once [finish] saved them. */
    private var finished: StoredRecording? = null

    @Synchronized
    fun write(bytes: ByteArray, count: Int) {
        check(!closed) { "Recording is already closed" }
        wav.write(bytes, 0, count)
        pcmBytes += count
        bytesSinceCheckpoint += count
        if (bytesSinceCheckpoint >= sampleRate * 2L) checkpoint()
    }

    /** Closes the audio file, saves [status] and returns the saved recording. */
    @Synchronized
    fun finish(status: String, error: String = "", microphoneRecovery: String = ""): StoredRecording {
        if (!closed) {
            try {
                checkpoint()
                // The one wait for storage, after capture has stopped, so a
                // saved recording survives the phone losing power.
                wav.fd.sync()
                wav.close()
                closed = true
                finished = store.finish(id, status, error = error, microphoneRecovery = microphoneRecovery)
            } finally {
                // Released once, even when finishing fails, so a broken
                // capture is never kept past the limit for ever.
                if (reserved) {
                    reserved = false
                    store.release(id)
                }
            }
        }
        return checkNotNull(finished) { "The recording could not be saved" }
    }

    /** Removes the recording when its microphone never started. */
    @Synchronized
    fun discard() {
        if (closed) return
        closed = true
        runCatching { wav.close() }
        if (reserved) {
            reserved = false
            store.discard(id)
        }
    }

    /**
     * Makes the file playable up to here by rewriting its header. It runs on
     * the microphone thread, so it never waits for storage: the written file
     * survives the app being killed, and [finish] forces it to disk once.
     * It touches only the audio file, never the store, so it takes no
     * shared lock.
     */
    private fun checkpoint() {
        val end = WavEncoder.HEADER_BYTES + pcmBytes
        wav.seek(0)
        wav.write(WavEncoder.header(pcmBytes, sampleRate))
        wav.seek(end)
        bytesSinceCheckpoint = 0
    }
}
