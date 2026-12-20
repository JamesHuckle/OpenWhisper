package com.openwhisper.android.dictation

import com.openwhisper.android.audio.ActiveRecording
import com.openwhisper.android.editor.EditorCommitResult
import com.openwhisper.android.editor.EditorSession
import com.openwhisper.android.editor.EditorSessionChannel
import com.openwhisper.android.editor.EditorSessionPort
import com.openwhisper.android.editor.EditorSnapshot
import com.openwhisper.android.recordings.RecordingStore
import com.openwhisper.android.transcription.TranscriptionManager
import java.io.File
import java.util.concurrent.Executor
import org.junit.Assert.assertEquals
import org.junit.Test

class DictationCoordinatorTest {
    @Test
    fun recordsFinalizesAndCommitsThroughInjectedPorts() {
        val backend = FakeDictationBackend()
        val editor = FakeEditorSessionPort()
        val states = mutableListOf<DictationState>()
        val copiedTranscripts = mutableListOf<String>()
        val coordinator = DictationCoordinator(
            { backend },
            editor,
            states::add,
            copiedTranscripts::add,
        )

        coordinator.onMicPressed()
        assertEquals(1, backend.startCount)
        assertEquals(DictationState.Listening, states.last())
        assertEquals(DictationState.Listening, coordinator.currentState)

        coordinator.onMicPressed()
        assertEquals(1, backend.finishCount)
        assertEquals(DictationState.Finalizing, states.last())

        // Pressing again while finalizing changes nothing.
        coordinator.onMicPressed()
        assertEquals(1, backend.finishCount)
        assertEquals(DictationState.Finalizing, coordinator.currentState)

        backend.listener?.onFinal("Hello world")
        assertEquals("Hello world", editor.committedText)
        assertEquals(listOf("Hello world"), copiedTranscripts)
        assertEquals(
            listOf(
                DictationState.Listening,
                DictationState.Finalizing,
                DictationState.Idle,
            ),
            states,
        )
    }

    @Test
    fun doesNotRecordWithoutSafeEditorSession() {
        val backend = FakeDictationBackend()
        val editor = FakeEditorSessionPort(session = null)
        val states = mutableListOf<DictationState>()
        val coordinator = DictationCoordinator({ backend }, editor, states::add)

        coordinator.onMicPressed()

        assertEquals(0, backend.startCount)
        assertEquals(DictationState.Failed("No safe editable field is focused"), states.last())
    }

    @Test
    fun aTranscriptThatIsNotInsertedIsCopiedTheUserIsToldWhyAndTheNextPressRecordsAgain() {
        val reasons = mutableSetOf<String>()
        for (result in EditorCommitResult.entries - EditorCommitResult.Committed) {
            val backend = FakeDictationBackend()
            val editor = FakeEditorSessionPort(commitResult = result)
            val states = mutableListOf<DictationState>()
            val copiedTranscripts = mutableListOf<String>()
            val notices = mutableListOf<String>()
            val coordinator = DictationCoordinator(
                { backend },
                editor,
                states::add,
                copiedTranscripts::add,
                notices::add,
            )

            coordinator.onMicPressed()
            coordinator.onMicPressed()
            backend.listener?.onFinal("private words")
            coordinator.onMicPressed()

            assertEquals(1, editor.commitCount)
            assertEquals(listOf("private words"), copiedTranscripts)
            assertEquals(
                "$result",
                listOf(
                    DictationState.Listening,
                    DictationState.Finalizing,
                    DictationState.Idle,
                    DictationState.Listening,
                ),
                states,
            )
            assertEquals(2, backend.startCount)
            reasons += notices.single()
        }
        // Each refusal has its own reason.
        assertEquals(3, reasons.size)
    }

    @Test
    fun aTranscriptThatIsNeitherInsertedNorCopiedIsAnError() {
        for (result in EditorCommitResult.entries) {
            val backend = FakeDictationBackend()
            val editor = FakeEditorSessionPort(commitResult = result)
            val coordinator = DictationCoordinator({ backend }, editor, {}, { false })

            coordinator.onMicPressed()
            coordinator.onMicPressed()
            backend.listener?.onFinal("lost words")

            val expected = if (result == EditorCommitResult.Committed) {
                DictationState.Idle
            } else {
                DictationState.Failed("The transcript could not be inserted or copied")
            }
            assertEquals("$result", expected, coordinator.currentState)
        }
    }

    @Test
    fun cancellationStopsBackendAndClearsCapturedSession() {
        val backend = FakeDictationBackend()
        val editor = FakeEditorSessionPort()
        val states = mutableListOf<DictationState>()
        val coordinator = DictationCoordinator({ backend }, editor, states::add)

        coordinator.onMicPressed()
        coordinator.cancel()

        assertEquals(1, backend.cancelCount)
        assertEquals(DictationState.Idle, states.last())
        assertEquals(DictationState.Idle, coordinator.currentState)
    }

    @Test
    fun cancellationReturnsToIdleFromFinalizingAndFailed() {
        val backend = FakeDictationBackend()
        val editor = FakeEditorSessionPort()
        val coordinator = DictationCoordinator({ backend }, editor, {})

        coordinator.onMicPressed()
        coordinator.onMicPressed()
        assertEquals(DictationState.Finalizing, coordinator.currentState)
        coordinator.cancel()
        assertEquals(DictationState.Idle, coordinator.currentState)

        coordinator.onMicPressed()
        backend.listener?.onError("network")
        assertEquals(DictationState.Failed("network"), coordinator.currentState)
        coordinator.cancel()
        assertEquals(DictationState.Idle, coordinator.currentState)
        assertEquals(0, editor.commitCount)
    }

    @Test
    fun cancellingWhenTheTranscriptArrivesDoesNotCommit() {
        val backend = FakeDictationBackend()
        val editor = FakeEditorSessionPort()
        val states = mutableListOf<DictationState>()
        lateinit var coordinator: DictationCoordinator
        coordinator = DictationCoordinator({ backend }, editor, states::add, { coordinator.cancel(); true })

        coordinator.onMicPressed()
        coordinator.onMicPressed()
        backend.listener?.onFinal("cancelled words")

        assertEquals(0, editor.commitCount)
        assertEquals(DictationState.Idle, states.last())
        assertEquals(DictationState.Idle, coordinator.currentState)
    }

    @Test
    fun lateFinalTranscriptCannotCorruptIdleState() {
        val backend = FakeDictationBackend()
        val editor = FakeEditorSessionPort()
        val states = mutableListOf<DictationState>()
        val copiedTranscripts = mutableListOf<String>()
        val coordinator = DictationCoordinator(
            { backend },
            editor,
            states::add,
            copiedTranscripts::add,
        )

        coordinator.onMicPressed()
        coordinator.onMicPressed()
        val staleListener = backend.listener
        coordinator.cancel()
        staleListener?.onFinal("stale")

        assertEquals(DictationState.Idle, states.last())
        assertEquals(DictationState.Idle, coordinator.currentState)
        assertEquals(0, editor.commitCount)
        assertEquals(emptyList<String>(), copiedTranscripts)
    }

    @Test
    fun errorsBecomeRecoverableFailures() {
        val backend = FakeDictationBackend()
        val editor = FakeEditorSessionPort()
        val states = mutableListOf<DictationState>()
        val coordinator = DictationCoordinator({ backend }, editor, states::add)

        coordinator.onMicPressed()
        backend.listener?.onError("Microphone unavailable")
        assertEquals(DictationState.Failed("Microphone unavailable"), states.last())

        coordinator.onMicPressed()
        assertEquals(2, backend.startCount)
        assertEquals(DictationState.Listening, states.last())
    }

    @Test
    fun aRefusedMicrophoneForegroundServiceFailsTheStartWithoutOpeningTheMicrophone() {
        var refusal: Exception? = SecurityException("Microphone permission is required")
        var opens = 0
        val unused = Executor { error("Nothing runs before a stop") }
        // As the service's live recorder: the foreground service first, then the microphone.
        val live = BufferedDictationBackend(
            recorder = {
                refusal?.let { throw it }
                opens += 1
                object : ActiveRecording {
                    override fun stop() = error("Not stopped in this test")
                    override fun cancel() = Unit
                }
            },
            transcriptions = TranscriptionManager(
                RecordingStore.forDirectory(File("unused")), { error("No upload") }, unused, unused, unused,
            ),
            background = unused,
            callbacks = unused,
        )
        val coordinator = DictationCoordinator({ live }, FakeEditorSessionPort(), {})

        coordinator.onMicPressed()
        assertEquals(0, opens)
        assertEquals(DictationState.Failed("Microphone permission is required"), coordinator.currentState)

        refusal = null
        coordinator.onMicPressed()
        assertEquals(1, opens)
        assertEquals(DictationState.Listening, coordinator.currentState)
    }

    @Test
    fun eachRecordingKeepsTheBackendSelectedWhenItStarted() {
        val events = mutableListOf<String>()
        val live = FakeDictationBackend("live", events)
        val demo = FakeDictationBackend("demo", events)
        var selected: DictationBackend = live
        val coordinator = DictationCoordinator(
            { events += "select"; selected },
            FakeEditorSessionPort(),
            { events += "render ${it::class.simpleName}" },
        )

        coordinator.onMicPressed()
        // Switching the setting during a recording affects only the next one.
        selected = demo
        coordinator.onMicPressed()
        live.listener?.onFinal("first")
        coordinator.onMicPressed()
        coordinator.cancel()
        coordinator.onMicPressed()
        demo.listener?.onError("network")
        coordinator.onMicPressed()

        assertEquals(
            listOf(
                "render Listening", "select", "live start",
                "render Finalizing", "live finish", "render Idle",
                "render Listening", "live cancel", "select", "demo start",
                "demo cancel", "render Idle",
                "render Listening", "select", "demo start", "render Failed",
                "render Listening", "demo cancel", "select", "demo start",
            ),
            events,
        )
    }
}

private class FakeDictationBackend(
    private val name: String = "backend",
    private val events: MutableList<String> = mutableListOf(),
) : DictationBackend {
    var startCount = 0
    var finishCount = 0
    var cancelCount = 0
    var listener: DictationBackend.Listener? = null

    override fun start(listener: DictationBackend.Listener) {
        startCount += 1
        this.listener = listener
        events += "$name start"
    }

    override fun finish() {
        finishCount += 1
        events += "$name finish"
    }

    override fun cancel() {
        cancelCount += 1
        events += "$name cancel"
    }
}

private class FakeEditorSessionPort(
    private val session: EditorSession? = EditorSession(
        "field-1",
        EditorSnapshot("", 0, 0),
        EditorSessionChannel.Accessibility,
    ),
    private val commitResult: EditorCommitResult = EditorCommitResult.Committed,
) : EditorSessionPort {
    var committedText: String? = null
    var commitCount = 0

    override fun begin(): EditorSession? = session

    override fun commit(session: EditorSession, transcript: String): EditorCommitResult {
        commitCount += 1
        committedText = transcript
        return commitResult
    }
}
