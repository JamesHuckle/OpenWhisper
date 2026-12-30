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
    private val afterDelay: (delayMs: Long, task: () -> Unit) -> Unit,
    /** True while mistakes are being selected and replaced: a letter typed then would replace one instead. */
    private val blockTyping: (Boolean) -> Unit,
    /** A fix could not be placed, so it and those before it were not written. */
    private val onUnplaced: () -> Unit,
) {
    /** [fixes] were found in [text], the field's accessibility text. */
    fun write(text: String, fixes: List<Fix>) {
        val lastFirst = fixes.sortedByDescending(Fix::start)
        if (connection() == null) return writeWhole(text, lastFirst)
        blockTyping(true)
        // A letter typed before the block works lands at the cursor as usual, so the cursor is read after it.
        afterDelay(BLOCK_WORKS_MS) {
            val before = connection()?.snapshot()
            if (before == null) {
                blockTyping(false)
                onUnplaced()
            } else {
                writeNext(text, lastFirst, before.offset + before.selectionEnd, KEYBOARD_SETTLE_MS)
            }
        }
    }

    /**
     * From the last fix to the first, so the ones still to write keep their places
     * in [text]. Ends with the cursor back at [cursor], counted in the whole field.
     */
    private fun writeNext(text: String, lastFirst: List<Fix>, cursor: Int, settleMs: Long) {
        val editor = connection()
        val fix = lastFirst.firstOrNull() ?: return finish(editor, cursor, placed = true)
        val seen = editor?.snapshot()
        val found = seen?.let { sameOccurrence(fix, text, it.text) }
        if (seen == null || found == null) return finish(editor, cursor, placed = false)
        val start = seen.offset + found
        editor.select(start, start + fix.original.length)
        afterDelay(settleMs) {
            if (editor.snapshot()?.selectedText() != fix.original) return@afterDelay finish(editor, cursor, placed = false)
            editor.commitText(fix.replacement)
            val fixed = text.replaceRange(fix.start, fix.end, fix.replacement)
            writeNext(fixed, lastFirst.drop(1), cursorAfter(cursor, start, fix), NEXT_FIX_MS)
        }
    }

    private fun finish(editor: InputConnectionEditor?, cursor: Int, placed: Boolean) {
        editor?.select(cursor, cursor)
        blockTyping(false)
        if (!placed) onUnplaced()
    }

    private fun writeWhole(text: String, lastFirst: List<Fix>) {
        val field = field() ?: return
        val before = field.snapshot()
        if (before.text != text) return
        field.setText(lastFirst.fold(text) { fixed, fix -> fixed.replaceRange(fix.start, fix.end, fix.replacement) })
        field.setSelection(lastFirst.fold(before.selectionEnd) { cursor, fix -> cursorAfter(cursor, fix.start, fix) })
    }

    private companion object {
        /** Android takes up to about 130 ms to send touches to the new blocking window (emulator, 30 Dec 2026). */
        const val BLOCK_WORKS_MS = 200L

        /** The keyboard must let go of the word it is composing, or a fix would replace that word. */
        const val KEYBOARD_SETTLE_MS = 150L

        /** By the next fix it is composing nothing. */
        const val NEXT_FIX_MS = 50L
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
