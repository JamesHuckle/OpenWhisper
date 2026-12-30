package com.openwhisper.android.editor

data class EditorSnapshot(
    val text: String,
    val selectionStart: Int,
    val selectionEnd: Int,
    /** Where [text] starts in the field's whole text, when only the part around the cursor was read. */
    val offset: Int = 0,
) {
    /** Third-party editors can report a selection that is outside their text. */
    val selectionIsValid: Boolean
        get() = selectionStart in 0..text.length && selectionEnd in 0..text.length
}

/** The field's whole [text] after the insertion, with the [cursor] at the insertion's end. */
data class InsertionPlan(val text: String, val cursor: Int)

/** Plans how [transcript] goes into the field, or null when it is blank and changes nothing. */
fun planInsertion(snapshot: EditorSnapshot, transcript: String): InsertionPlan? {
    if (transcript.isBlank()) return null

    val (start, end) = if (snapshot.selectionIsValid) {
        listOf(snapshot.selectionStart, snapshot.selectionEnd).sorted()
    } else {
        listOf(snapshot.text.length, snapshot.text.length)
    }
    val prefix = snapshot.text.substring(0, start)
    val suffix = snapshot.text.substring(end)
    var insertion = transcript.trim()
    if (prefix.lastOrNull()?.isLetterOrDigit() == true &&
        insertion.firstOrNull()?.isLetterOrDigit() == true
    ) {
        insertion = " $insertion"
    }
    if (insertion.lastOrNull()?.isLetterOrDigit() == true &&
        suffix.firstOrNull()?.isLetterOrDigit() == true
    ) {
        insertion += " "
    }
    return InsertionPlan(prefix + insertion + suffix, cursor = start + insertion.length)
}
