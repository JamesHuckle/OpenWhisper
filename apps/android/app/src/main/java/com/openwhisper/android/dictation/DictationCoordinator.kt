package com.openwhisper.android.dictation

import com.openwhisper.android.editor.EditorCommitResult
import com.openwhisper.android.editor.EditorSessionPort

interface DictationBackend {
    interface Listener {
        fun onFinal(text: String)
        fun onError(message: String)
    }

    fun start(listener: Listener)
    fun finish()
    fun cancel()
}

/** [selectBackend] picks the backend at each start; that recording keeps it until it ends. */
class DictationCoordinator(
    private val selectBackend: () -> DictationBackend,
    private val editor: EditorSessionPort,
    private val render: (DictationState) -> Unit,
    /** Copies the transcript before it is inserted; false when that failed. */
    private val onTranscriptReady: (String) -> Boolean = { true },
    /** Tells the user why a copied transcript was not inserted. */
    private val onNotInserted: (String) -> Unit = {},
) : DictationBackend.Listener {
    private var state: DictationState = DictationState.Idle
    private var backend: DictationBackend? = null

    val currentState: DictationState
        get() = state

    fun onMicPressed() {
        when (state) {
            DictationState.Idle,
            is DictationState.Failed,
            -> start()
            DictationState.Listening -> finish()
            DictationState.Finalizing -> Unit
        }
    }

    fun cancel() {
        if (state !is DictationState.Idle) {
            backend?.cancel()
            backend = null
        }
        transition(DictationState.Idle)
    }

    override fun onFinal(text: String) {
        if (state !is DictationState.Finalizing) return
        val copied = onTranscriptReady(text)
        // The transcript callback may have cancelled the session; then nothing is inserted.
        if (state !is DictationState.Finalizing) return
        val notInserted = when (editor.commit(text)) {
            EditorCommitResult.Committed -> null
            EditorCommitResult.NoField -> "No text box is open; transcript was copied, not inserted"
            EditorCommitResult.ProtectedField -> "Password and private boxes are not typed into; transcript was not inserted"
            EditorCommitResult.Unsupported -> "This field does not support safe text insertion"
        }
        if (notInserted != null && !copied) return onError("The transcript could not be inserted or copied")
        // Text that is copied but not inserted (no box is open any more, say) is no
        // error: the user is told why, and the microphone is ready for the next dictation.
        transition(DictationState.Idle)
        notInserted?.let(onNotInserted)
    }

    override fun onError(message: String) {
        transition(DictationState.Failed(message))
    }

    private fun start() {
        if (!editor.begin()) {
            transition(DictationState.Failed("No safe editable field is focused"))
            return
        }
        transition(DictationState.Listening)
        backend?.cancel()
        backend = selectBackend().also { it.start(this) }
    }

    private fun finish() {
        transition(DictationState.Finalizing)
        backend?.finish()
    }

    private fun transition(next: DictationState) {
        state = next
        render(next)
    }
}
