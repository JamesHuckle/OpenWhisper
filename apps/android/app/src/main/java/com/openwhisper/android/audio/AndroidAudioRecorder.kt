package com.openwhisper.android.audio

import android.Manifest
import android.content.Context
import android.content.pm.PackageManager
import android.media.AudioFormat
import android.media.AudioManager
import android.media.AudioRecord
import android.media.MediaRecorder
import android.os.Build
import com.openwhisper.android.recordings.PcmRecordingWriter
import com.openwhisper.android.recordings.RecordingStore
import com.openwhisper.android.recordings.StoredRecording
import java.text.DateFormat
import java.util.Date
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import kotlin.math.max
import kotlin.math.min
import kotlin.math.sqrt

private const val SAMPLE_RATE = 16_000

/**
 * @param onAmplitude optional sink invoked from the audio thread with a normalized
 *   RMS level (0..1) roughly every 64 ms of captured audio.
 *   Used to drive the live volume meter in the overlay.
 */
class AndroidAudioRecorder(
    private val context: Context,
    private val recordingStore: RecordingStore,
    private val onNotice: (String) -> Unit,
    private val onAmplitude: ((Float) -> Unit)? = null,
) : PcmRecorder {
    /** The recording that holds the microphone, until its clean-up finishes. */
    @Volatile
    private var active: MicrophoneRecording? = null

    @Synchronized
    override fun start(): ActiveRecording {
        check(active == null) { "Microphone is already recording" }
        val minimum = AudioRecord.getMinBufferSize(
            SAMPLE_RATE,
            AudioFormat.CHANNEL_IN_MONO,
            AudioFormat.ENCODING_PCM_16BIT,
        )
        check(minimum > 0) { "This device does not support 16 kHz microphone capture" }
        val bufferSize = max(minimum * 2, 8_192)
        val recorder = createRecorder(bufferSize)
        val sink = try {
            recordingStore.beginPcm(
                "Recording ${DateFormat.getDateTimeInstance().format(Date())}",
                SAMPLE_RATE,
            )
        } catch (error: Exception) {
            recorder.release()
            throw error
        }
        try {
            recorder.startChecked()
        } catch (error: Exception) {
            runCatching { sink.finish("capture_failed") }
            throw error
        }

        lateinit var recording: MicrophoneRecording
        recording = MicrophoneRecording(
            recorder, sink, bufferSize, onAmplitude,
            createReplacement = { createRecorder(bufferSize) },
            muteReason = ::muteReason,
            onNotice = { message ->
                context.mainExecutor.execute { if (active === recording) onNotice(message) }
            },
        ) {
            synchronized(this@AndroidAudioRecorder) { active = null }
        }
        active = recording
        recording.startReading()
        return recording
    }

    private fun muteReason(recorder: AudioRecord): String? = when {
        context.getSystemService(AudioManager::class.java)?.isMicrophoneMute == true ->
            "Android reports a muted microphone. Check mic access"
        Build.VERSION.SDK_INT >= 29 && recorder.activeRecordingConfiguration?.isClientSilenced == true ->
            "Android has silenced the microphone. End any call or other recording"
        else -> null
    }

    private fun createRecorder(bufferSize: Int): AudioRecord {
        // Permission may have changed since the original recording started.
        if (context.checkSelfPermission(Manifest.permission.RECORD_AUDIO) != PackageManager.PERMISSION_GRANTED) {
            throw SecurityException("Microphone permission is required")
        }
        val recorder = AudioRecord.Builder()
            .setAudioSource(MediaRecorder.AudioSource.MIC)
            .setAudioFormat(
                AudioFormat.Builder()
                    .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                    .setSampleRate(SAMPLE_RATE)
                    .setChannelMask(AudioFormat.CHANNEL_IN_MONO)
                    .build(),
            )
            .setBufferSizeInBytes(bufferSize)
            .build()
        if (recorder.state != AudioRecord.STATE_INITIALIZED) {
            recorder.release()
            throw IllegalStateException("Microphone could not be initialized")
        }

        return recorder
    }
}

private fun AudioRecord.startChecked() {
    try {
        startRecording()
        check(recordingState == AudioRecord.RECORDSTATE_RECORDING) { "Microphone did not start" }
    } catch (error: Exception) {
        release()
        throw error
    }
}

/**
 * One recording on the microphone, with its own recorder, file and read
 * thread. Stop or cancel cleans it up once, and [onReleased] runs when the
 * microphone is free again.
 */
internal class MicrophoneRecording(
    recorder: AudioRecord,
    private val sink: PcmRecordingWriter,
    bufferSize: Int,
    private val onAmplitude: ((Float) -> Unit)?,
    private val createReplacement: (() -> AudioRecord)? = null,
    private val muteReason: (AudioRecord) -> String? = { null },
    private val onNotice: (String) -> Unit = {},
    private val onReleased: () -> Unit,
) : ActiveRecording {
    private var recorder: AudioRecord? = recorder
    private val capturing = AtomicBoolean(true)
    private val ended = AtomicBoolean(false)
    private val released = CountDownLatch(1)
    @Volatile
    private var readFailure: String? = null
    private val readThread = Thread({ readLoop(bufferSize) }, "openwhisper-audio").apply {
        priority = Thread.MAX_PRIORITY
    }

    fun startReading() = readThread.start()

    override fun stop(): StoredRecording {
        check(ended.compareAndSet(false, true)) { "Microphone was not recording" }
        release(joinMillis = 2_000)
        val failure = readFailure
        val recording = try {
            sink.finish(if (failure == null) "saved" else "capture_failed", failure.orEmpty())
        } catch (error: Exception) {
            // The capture's own failure is the one to report, not the save's.
            // Naming the raw audio keeps the dictation from offering it.
            failure?.let { throw IllegalStateException("$it. Raw audio could not be saved.", error) }
            throw error
        }
        failure?.let { throw IllegalStateException("$it. Raw audio was saved in OpenWhisper.") }
        return recording
    }

    override fun cancel() {
        if (ended.compareAndSet(false, true)) {
            release(joinMillis = 1_000)
            runCatching { sink.finish("cancelled") }
        } else {
            // A stop is cleaning up; wait for it so the next recording can start.
            released.await(STOP_CLEANUP_MILLIS, TimeUnit.MILLISECONDS)
        }
    }

    private fun release(joinMillis: Long) {
        var interrupted = false
        try {
            capturing.set(false)
            synchronized(this) { runCatching { recorder?.stop() } }
            // An interrupt does not end the wait early: the read thread may
            // still be about to write, so it gets its whole time to finish.
            val deadline = System.nanoTime() + TimeUnit.MILLISECONDS.toNanos(joinMillis)
            while (readThread.isAlive) {
                val left = TimeUnit.NANOSECONDS.toMillis(deadline - System.nanoTime())
                if (left <= 0) break
                try {
                    readThread.join(left)
                } catch (_: InterruptedException) {
                    interrupted = true
                }
            }
            recorder?.release()
        } finally {
            onReleased()
            released.countDown()
            // Still free the microphone and save the file; the caller sees
            // the interrupt afterwards.
            if (interrupted) Thread.currentThread().interrupt()
        }
    }

    // A replacement is built off the UI thread. If Stop won while Android was
    // building it, release it without ever starting a second capture.
    private fun reopen(create: () -> AudioRecord): Boolean {
        synchronized(this) {
            if (ended.get()) return false
            val old = recorder
            recorder = null
            runCatching { old?.stop() }
            old?.release()
        }
        val next = create()
        synchronized(this) {
            if (ended.get()) {
                next.release()
                return false
            }
            next.startChecked()
            recorder = next
            return true
        }
    }

    private fun readLoop(bufferSize: Int) {
        val buffer = ByteArray(bufferSize)
        // Read in short windows so the live meter updates ~16×/second.
        val readLength = min(buffer.size, AMPLITUDE_WINDOW_BYTES)
        var retry = createReplacement
        var silentBytes = 0L
        var emptySince: Long? = null
        var heardSound = false
        var warned = false
        var reconnecting = false
        while (capturing.get()) {
            val input = recorder ?: return
            val count = try {
                input.read(buffer, 0, readLength, AudioRecord.READ_BLOCKING)
            } catch (_: IllegalStateException) {
                AudioRecord.ERROR_INVALID_OPERATION
            }
            if (count > 0) {
                emptySince = null
                try {
                    sink.write(buffer, count)
                } catch (error: Exception) {
                    // A read that outlived the stop's wait finds the file
                    // already saved and closed, so its samples are dropped.
                    // Any other failed write (full storage), even the last one
                    // during a stop, ends the recording; the stop reports it.
                    // Neither crashes the app.
                    capturing.set(false)
                    if (error !is IllegalStateException) readFailure = "Could not save the rest of the recording"
                    return
                }
                val level = amplitude(buffer, count)
                onAmplitude?.invoke(level)
                if (level > 0f) {
                    heardSound = true
                    silentBytes = 0
                    readFailure = null
                    if (warned || reconnecting) onNotice("Microphone signal restored. Repeat any missed words.")
                    reconnecting = false
                    warned = false
                    continue
                }
                silentBytes += count
                if (silentBytes < SILENT_BYTES || warned) continue
                silentBytes = 0
            } else if (count == 0) {
                // A blocking read can still return nothing. Don't spin at full CPU.
                Thread.sleep(20)
                val now = System.nanoTime()
                if (emptySince == null) emptySince = now
                if (now - emptySince < EMPTY_READ_NANOS || warned) continue
            }
            if (!capturing.get()) return
            val mute = if (count >= 0) runCatching { muteReason(input) }.getOrNull() else null
            val stalled = count == 0 && mute == null
            val replacement = retry
            if (replacement != null && (count == AudioRecord.ERROR_DEAD_OBJECT || stalled)) {
                retry = null
                onAmplitude?.invoke(0f)
                onNotice("Microphone disconnected. Reconnecting…")
                try {
                    if (!reopen(replacement)) return
                    reconnecting = true
                    silentBytes = 0
                    emptySince = null
                    warned = false
                    continue
                } catch (_: Exception) {
                    readFailure = "Microphone could not reconnect"
                }
            } else if (count < 0) {
                readFailure = audioReadFailure(count, true)
            } else {
                // Keep listening on this input. Android can unmute it in place.
                // After speech, a noise gate can turn a normal pause into zeros.
                if (heardSound && count > 0 && mute == null) continue
                val message = mute ?: "No microphone signal. Check mic access and other recording apps"
                if (!heardSound) readFailure = message
                onAmplitude?.invoke(0f)
                onNotice("$message.")
                warned = true
                continue
            }
            onAmplitude?.invoke(0f)
            onNotice("${readFailure}. Stop and try again.")
            return
        }
    }

    private fun amplitude(buffer: ByteArray, count: Int): Float {
        val samples = count / 2
        if (samples <= 0) return 0f
        var sumSquares = 0.0
        var i = 0
        while (i + 1 < count) {
            // Signed 16-bit little-endian sample.
            val sample = ((buffer[i + 1].toInt() shl 8) or (buffer[i].toInt() and 0xFF)).toShort()
            val normalized = sample / 32_768.0
            sumSquares += normalized * normalized
            i += 2
        }
        return sqrt(sumSquares / samples).toFloat()
    }

    private companion object {
        // 1024 samples (16-bit mono) ≈ 64 ms at 16 kHz.
        const val AMPLITUDE_WINDOW_BYTES = 2_048
        // 1.5 s of exact digital zeros, never a threshold on quiet speech.
        const val SILENT_BYTES = SAMPLE_RATE * 3
        const val EMPTY_READ_NANOS = 1_500_000_000L
        // A stop's longest clean-up: its 2 s wait for the read thread, and some.
        const val STOP_CLEANUP_MILLIS = 2_500L
    }
}

internal fun audioReadFailure(count: Int, isRecording: Boolean): String? = when {
    !isRecording || count >= 0 -> null
    count == AudioRecord.ERROR_DEAD_OBJECT -> "Microphone disconnected while recording"
    else -> "Microphone read failed ($count)"
}
