package com.openwhisper.android.audio

import android.Manifest
import android.content.Context
import android.content.pm.PackageManager
import android.media.AudioDeviceInfo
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

internal const val SAMPLE_RATE = 16_000

internal enum class MicrophoneInput(val source: Int) {
    MIC(MediaRecorder.AudioSource.MIC),
    SPEECH(MediaRecorder.AudioSource.VOICE_RECOGNITION),
    RAW(MediaRecorder.AudioSource.UNPROCESSED),
}

/** Remember a working source briefly, never a particular headset or device. */
internal class MicrophonePreference {
    @Volatile private var preferred = MicrophoneInput.MIC
    @Volatile private var lastSignal = 0L

    fun remember(source: MicrophoneInput, now: Long = System.nanoTime()) {
        lastSignal = now
        preferred = source
    }

    fun start(create: (MicrophoneInput) -> AudioRecord): Pair<MicrophoneInput, AudioRecord> {
        fun open(source: MicrophoneInput) = source to create(source).apply { startChecked() }
        val source = preferred
        if (source != MicrophoneInput.MIC && System.nanoTime() - lastSignal < TimeUnit.MINUTES.toNanos(10)) {
            try {
                return open(source)
            } catch (error: RuntimeException) {
                if (error is SecurityException) throw error
                // A cached input may disappear or refuse to start after a route change.
                preferred = MicrophoneInput.MIC
            }
        }
        return open(MicrophoneInput.MIC)
    }
}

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
    private val preference = MicrophonePreference()
    private val audioManager = context.getSystemService(AudioManager::class.java)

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
        // The file is ready before the microphone starts, so a store slowed by
        // an import or the disk never makes the first read overrun the
        // microphone's buffer. A start that fails removes that empty
        // recording without pushing a saved one out of the history.
        val sink = recordingStore.beginPcm(
            "Recording ${DateFormat.getDateTimeInstance().format(Date())}",
            SAMPLE_RATE,
        )
        val (initialInput, recorder) = try {
            preference.start { createRecorder(bufferSize, it) }
        } catch (error: Exception) {
            sink.discard()
            throw error
        }

        lateinit var recording: MicrophoneRecording
        recording = MicrophoneRecording(
            recorder, sink, bufferSize, onAmplitude,
            initialInput = initialInput,
            createReplacement = { source -> createRecorder(bufferSize, source, preferPhone = true) },
            muteReason = ::muteReason,
            noSignalReason = {
                if (audioManager?.mode == AudioManager.MODE_IN_COMMUNICATION) {
                    "Android is in voice chat mode. End the call or close the voice chat app"
                } else {
                    "No microphone signal. Check mic access and other recording apps"
                }
            },
            describeInput = ::describeInput,
            onSignal = { source -> if (active === recording) preference.remember(source) },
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
        audioManager?.isMicrophoneMute == true ->
            "Android reports a muted microphone. Check mic access"
        audioManager?.mode == AudioManager.MODE_IN_CALL ->
            "Android reports a phone call. Try again after the call"
        Build.VERSION.SDK_INT >= 29 && recorder.activeRecordingConfiguration?.isClientSilenced == true ->
            "Android has silenced the microphone. End any call or other recording"
        else -> null
    }

    private fun describeInput(recorder: AudioRecord): String {
        val mode = when (val value = audioManager?.mode) {
            AudioManager.MODE_NORMAL -> "normal"
            AudioManager.MODE_IN_CALL -> "phone call"
            AudioManager.MODE_IN_COMMUNICATION -> "communication"
            else -> value.toString()
        }
        val route = recorder.routedDevice?.type
        val device = if (route == AudioDeviceInfo.TYPE_BUILTIN_MIC) "phone mic" else "device ${route ?: "unknown"}"
        val callDevice = if (Build.VERSION.SDK_INT >= 31) {
            runCatching { audioManager?.communicationDevice?.type }.getOrNull()
        } else null
        val silenced = if (Build.VERSION.SDK_INT >= 29) {
            runCatching { recorder.activeRecordingConfiguration?.isClientSilenced }.getOrNull()
        } else null
        // Android may anonymise or omit other clients. These are source types,
        // including our own recorder, never identities or proof of another app.
        val sources = runCatching {
            audioManager?.activeRecordingConfigurations?.joinToString(limit = 5) { it.clientAudioSource.toString() }
        }.getOrNull()
        return "$mode, $device, call device ${callDevice ?: "-"}, silenced ${silenced ?: "unknown"}, inputs [${sources ?: "?"}]"
    }

    private fun createRecorder(bufferSize: Int, input: MicrophoneInput, preferPhone: Boolean = false): AudioRecord {
        // Permission may have changed since the original recording started.
        if (context.checkSelfPermission(Manifest.permission.RECORD_AUDIO) != PackageManager.PERMISSION_GRANTED) {
            throw SecurityException("Microphone permission is required")
        }
        val recorder = AudioRecord.Builder()
            .setAudioSource(input.source)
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

        if (preferPhone) {
            // This is a preference on this recorder only. Never change call mode,
            // disconnect Bluetooth, or unmute the system microphone.
            runCatching {
                audioManager?.getDevices(AudioManager.GET_DEVICES_INPUTS)
                    ?.firstOrNull { it.type == AudioDeviceInfo.TYPE_BUILTIN_MIC }
                    ?.let { recorder.setPreferredDevice(it) }
            }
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
    private val initialInput: MicrophoneInput = MicrophoneInput.MIC,
    private val createReplacement: ((MicrophoneInput) -> AudioRecord)? = null,
    private val muteReason: (AudioRecord) -> String? = { null },
    private val noSignalReason: () -> String = { "No microphone signal" },
    private val describeInput: (AudioRecord) -> String = { "" },
    private val onSignal: (MicrophoneInput) -> Unit = {},
    private val onNotice: (String) -> Unit = {},
    private val onReleased: () -> Unit,
) : ActiveRecording {
    private var recorder: AudioRecord? = recorder
    private val capturing = AtomicBoolean(true)
    private val ended = AtomicBoolean(false)
    private val released = CountDownLatch(1)
    @Volatile
    private var readFailure: String? = null
    @Volatile
    private var recoveryDetails = ""
    private val readThread = Thread({ readLoop(bufferSize) }, "openwhisper-audio").apply {
        priority = Thread.MAX_PRIORITY
    }

    fun startReading() = readThread.start()

    override fun stop(): StoredRecording {
        check(ended.compareAndSet(false, true)) { "Microphone was not recording" }
        release(joinMillis = 2_000)
        val failure = readFailure
        val recording = try {
            sink.finish(if (failure == null) "saved" else "capture_failed", failure.orEmpty(), recoveryDetails)
        } catch (error: Exception) {
            // The capture's own failure is the one to report, not the save's.
            // Naming the raw audio keeps the dictation from offering it.
            failure?.let { throw IllegalStateException("$it. Raw audio could not be saved.", error) }
            throw error
        }
        failure?.let {
            val details = if (recoveryDetails.isEmpty()) "" else "\n\n$recoveryDetails"
            throw IllegalStateException("$it. Raw audio was saved in OpenWhisper.$details")
        }
        return recording
    }

    override fun cancel() {
        if (ended.compareAndSet(false, true)) {
            release(joinMillis = 1_000)
            runCatching { sink.finish("cancelled", microphoneRecovery = recoveryDetails) }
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

    // The recorder is null while a replacement that could not start is noted.
    private fun noteInput(source: MicrophoneInput, input: AudioRecord?, result: String) {
        val details = input?.let { runCatching { describeInput(it) }.getOrNull() }.orEmpty()
        val line = "$source $result" + if (details.isBlank()) "" else " ($details)"
        recoveryDetails = if (recoveryDetails.isEmpty()) line else "$recoveryDetails\n$line"
    }

    private val signalActions = object : MicrophoneSignalActions {
        override fun note(source: MicrophoneInput, result: String) = noteInput(source, recorder, result)
        override fun fail(failure: String?) { readFailure = failure }
        override fun notice(message: String) = onNotice(message)
        override fun clearMeter() { onAmplitude?.invoke(0f) }
        override fun signal(source: MicrophoneInput) = onSignal(source)
        override fun describeNoSignal() = runCatching { noSignalReason() }.getOrDefault("No microphone signal")
        override fun openReplacement(source: MicrophoneInput) = reopen { createReplacement!!(source) }
    }

    private fun readLoop(bufferSize: Int) {
        val buffer = ByteArray(bufferSize)
        // Read in short windows so the live meter updates ~16×/second.
        val readLength = min(buffer.size, AMPLITUDE_WINDOW_BYTES)
        val watch = MicrophoneSignalWatch(initialInput, canReopen = createReplacement != null, signalActions)
        while (capturing.get()) {
            val input = recorder ?: return
            val count = try {
                input.read(buffer, 0, readLength, AudioRecord.READ_BLOCKING)
            } catch (_: IllegalStateException) {
                AudioRecord.ERROR_INVALID_OPERATION
            }
            val quiet = if (count > 0) {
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
                watch.samples(count, level)
            } else if (count == 0) {
                // A blocking read can still return nothing. Don't spin at full CPU.
                Thread.sleep(20)
                watch.emptyRead(System.nanoTime())
            } else {
                true
            }
            if (!quiet) continue
            if (!capturing.get()) return
            val mute = if (count >= 0) runCatching { muteReason(input) }.getOrNull() else null
            if (!watch.check(count, mute)) return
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
        // A stop's longest clean-up: its 2 s wait for the read thread, and some.
        const val STOP_CLEANUP_MILLIS = 2_500L
    }
}

internal fun audioReadFailure(count: Int, isRecording: Boolean): String? = when {
    !isRecording || count >= 0 -> null
    count == AudioRecord.ERROR_DEAD_OBJECT -> "Microphone disconnected while recording"
    else -> "Microphone read failed ($count)"
}
