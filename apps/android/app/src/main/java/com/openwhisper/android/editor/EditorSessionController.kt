package com.openwhisper.android.editor

data class EditorAvailability(
    val isPassword: Boolean = false,
    val isSensitive: Boolean = false,
) {
    val allowsDictation: Boolean get() = !isPassword && !isSensitive
}

/** A focused field dictation can read and write, through either channel. */
interface DictationField {
    /** The field's password and sensitive flags, read without copying its text. */
    val availability: EditorAvailability

    /** The field's text and selection, or null when it cannot be read safely. */
    fun snapshot(): EditorSnapshot?

    /** Writes [plan], made from [captured], into the field and leaves the cursor after the new text. */
    fun write(captured: EditorSnapshot, plan: InsertionPlan): Boolean
}

/** A field found in the accessibility tree: it replaces the whole text, then moves the cursor. */
interface EditableNode : DictationField {
    override fun snapshot(): EditorSnapshot

    /** Reads the field again; false when it has left the screen or takes no text any more. */
    fun refresh(): Boolean
    fun setText(text: String): Boolean
    fun setSelection(cursor: Int): Boolean

    override fun write(captured: EditorSnapshot, plan: InsertionPlan): Boolean {
        if (!setText(plan.text)) return false
        setSelection(plan.cursor)
        return true
    }
}

/** A field reached through the accessibility input method: it commits only the new text. */
interface InputConnectionEditor : DictationField {
    /** The text around the cursor, or null when the connection returns none. */
    fun surroundingText(): EditorSnapshot?
    fun commitText(text: String): Boolean

    /** Selects the characters from [start] until [end] of the field's whole text. */
    fun select(start: Int, end: Int)

    /** Null when the selection is outside the text: commitText could not place the insertion. */
    override fun snapshot(): EditorSnapshot? = surroundingText()?.takeIf { it.selectionIsValid }

    override fun write(captured: EditorSnapshot, plan: InsertionPlan): Boolean {
        val start = minOf(captured.selectionStart, captured.selectionEnd)
        return commitText(plan.text.substring(start, plan.cursor))
    }
}

enum class EditorCommitResult {
    Committed,
    NoField,
    ProtectedField,
    Unsupported,
}

interface EditorSessionPort {
    /** Remembers the focused field; false when no field that allows dictation has focus. */
    fun begin(): Boolean
    fun commit(transcript: String): EditorCommitResult
}

/**
 * Writes the transcript into the field that has focus when dictation ends, at its cursor
 * then, wherever dictation started. When nothing has focus any more it goes into the field
 * dictation started in, while that is still on screen.
 *
 * The keyboard's input connection comes first: it types like a keyboard, so every app
 * leaves the cursor after the new text. Replacing the whole text through the accessibility
 * tree is for fields without a usable connection (and Android 12 and older).
 */
class EditorSessionController(
    private val accessibility: () -> EditableNode?,
    private val inputConnection: () -> InputConnectionEditor?,
) : EditorSessionPort {
    private var startField: EditableNode? = null

    override fun begin(): Boolean {
        val node = accessibility()
        startField = node
        // The node answers at once; a connection can wait seconds for a busy app.
        val fields = listOfNotNull(node, inputConnection())
        return fields.all { it.availability.allowsDictation } && fields.any { it.snapshot() != null }
    }

    override fun commit(transcript: String): EditorCommitResult {
        val fields = listOfNotNull(inputConnection(), accessibility())
            .ifEmpty { listOfNotNull(startField?.takeIf { it.refresh() }) }
        if (fields.isEmpty()) return EditorCommitResult.NoField
        if (!fields.all { it.availability.allowsDictation }) return EditorCommitResult.ProtectedField

        val written = fields.any { field ->
            val current = field.snapshot() ?: return@any false
            // A blank transcript has nothing to write.
            val plan = planInsertion(current, transcript) ?: return@any true
            field.write(current, plan)
        }
        return if (written) EditorCommitResult.Committed else EditorCommitResult.Unsupported
    }
}
