package com.openwhisper.android.proofread

import com.openwhisper.android.editor.EditableNode
import com.openwhisper.android.editor.EditorSnapshot
import com.openwhisper.android.editor.InputConnectionEditor

/**
 * Writes accepted fixes into the focused field. The input connection replaces
 * only each mistake, so bold text, lists and the word still being typed stay as
 * they are. It counts characters differently from the accessibility text (web
 * pages leave out empty lines there and add bullets), so each mistake is found
 * again in the connection's own text.
 */
class FixWriter(
    private val field: () -> EditableNode?,
    /** Null before Android 13, where the whole text is written instead. */
    private val connection: () -> InputConnectionEditor?,
    /** Runs the task once the keyboard has let go of the word it is composing. */
    private val onceKeyboardSettles: (() -> Unit) -> Unit,
    /** A fix could not be placed; the text was left alone. */
    private val onUnplaced: () -> Unit,
) {
    /** [fixes] were found in [text], the field's accessibility text. */
    fun write(text: String, fixes: List<Fix>) {
        val lastFirst = fixes.sortedByDescending(Fix::start)
        if (connection() == null) writeWhole(text, lastFirst) else writeNext(text, lastFirst)
    }

    /** From the last fix to the first, so the ones still to write keep their places in [text]. */
    private fun writeNext(text: String, lastFirst: List<Fix>) {
        val fix = lastFirst.firstOrNull() ?: return
        val editor = connection()
        val before = editor?.snapshot()
        val start = before?.let { sameOccurrence(fix, text, it.text) }
        if (before == null || start == null) return onUnplaced()
        val end = start + fix.original.length
        editor.select(before.offset + start, before.offset + end)
        onceKeyboardSettles {
            val placed = editor.snapshot()?.selectedText() == fix.original
            if (placed) editor.commitText(fix.replacement)
            val cursor = before.selectionEnd
            val restored = if (placed) cursorAfter(cursor, start, fix) else cursor
            editor.select(before.offset + restored, before.offset + restored)
            if (placed) writeNext(text.replaceRange(fix.start, fix.end, fix.replacement), lastFirst.drop(1)) else onUnplaced()
        }
    }

    private fun writeWhole(text: String, lastFirst: List<Fix>) {
        val field = field() ?: return
        val before = field.snapshot()
        if (before.text != text) return
        field.setText(lastFirst.fold(text) { fixed, fix -> fixed.replaceRange(fix.start, fix.end, fix.replacement) })
        field.setSelection(lastFirst.fold(before.selectionEnd) { cursor, fix -> cursorAfter(cursor, fix.start, fix) })
    }
}

private fun EditorSnapshot.selectedText() =
    text.substring(minOf(selectionStart, selectionEnd), maxOf(selectionStart, selectionEnd))

/** Where a cursor at [cursor] belongs once [fix] is written at [start]. */
internal fun cursorAfter(cursor: Int, start: Int, fix: Fix): Int = when {
    cursor <= start -> cursor
    cursor >= start + fix.original.length -> cursor + fix.replacement.length - fix.original.length
    else -> start + fix.replacement.length
}

/**
 * Where [fix], found in [text], stands in [other]: the same one of its equal
 * occurrences, or null unless both texts hold the same number of them. Up to
 * [CONTEXT] characters around it on its own line must match too.
 */
internal fun sameOccurrence(fix: Fix, text: String, other: String): Int? {
    val here = occurrences(fix.original, text)
    val there = occurrences(fix.original, other)
    val start = there.getOrNull(here.indexOf(fix.start)).takeIf { here.size == there.size } ?: return null
    val after = text.substring(fix.end).lineSequence().first().take(CONTEXT)
    return start.takeIf { plain(other.substring(start + fix.original.length)).startsWith(plain(after)) }
}

private fun occurrences(word: String, text: String): List<Int> =
    if (word.isEmpty()) emptyList() else generateSequence(text.indexOf(word)) { text.indexOf(word, it + 1) }.takeWhile { it >= 0 }.toList()

/** Web pages write some spaces as no-break spaces. */
private fun plain(text: String) = text.replace('\u00A0', ' ')

private const val CONTEXT = 12
