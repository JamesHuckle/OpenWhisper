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
        afterDelay(BLOCK_WORKS_MS) { writeNext(text, lastFirst, cursor = null, KEYBOARD_SETTLE_MS) }
    }

    /**
     * From the last fix to the first, so the ones still to write keep their places
     * in [text]. Ends with the cursor back at [cursor], counted in the whole field
     * (null until the first fix reads it), after the letters in [typed], which arrived while a mistake was selected.
     */
    private fun writeNext(text: String, lastFirst: List<Fix>, cursor: Int?, settleMs: Long, typed: String = "") {
        val editor = connection()
        val fix = lastFirst.firstOrNull() ?: return finish(editor, cursor, typed, placed = true)
        val seen = editor?.snapshot()
        val found = seen?.let { sameOccurrence(fix, text, it.text) }
        if (seen == null || found == null) return finish(editor, cursor, typed, placed = false)
        val start = seen.offset + found
        val from = cursor ?: (seen.offset + seen.selectionEnd)
        editor.select(start, start + fix.original.length)
        afterDelay(settleMs) {
            val late = replaceSelected(editor, Place(seen, found, fix.original), fix.replacement)
                ?: return@afterDelay finish(editor, from, typed, placed = false)
            val arrived = if (cursor == null) lettersAtCursor(editor, seen, found, fix) else 0
            val fixed = text.replaceRange(fix.start, fix.end, fix.replacement)
            writeNext(fixed, lastFirst.drop(1), cursorAfter(from, start, fix) + arrived, NEXT_FIX_MS, typed + late)
        }
    }

    /**
     * Writes the fix over its selected mistake. A slow phone can deliver a letter
     * typed before the block into the selection, so the text is read back and the
     * letters found there are returned. Null when the fix could not be written.
     */
    private fun replaceSelected(editor: InputConnectionEditor, place: Place, replacement: String): String? {
        val now = editor.snapshot() ?: return null
        val replaced = if (now.selectedText() == place.original) "" else place.typedOver(now) ?: return null
        if (replaced.isNotEmpty() && !select(editor, place, replaced)) return null
        editor.commitText(replacement)
        val written = editor.snapshot()?.let(place::inside).orEmpty()
        val beside = lettersBeside(replacement, written)
        if (beside.isNotEmpty() && select(editor, place, written)) editor.commitText(replacement)
        return replaced + beside
    }

    /** How many letters arrived at the cursor after [seen] was read but before the mistake was selected. */
    private fun lettersAtCursor(editor: InputConnectionEditor, seen: EditorSnapshot, found: Int, fix: Fix): Int {
        val fixed = seen.copy(text = seen.text.replaceRange(found, found + fix.original.length, fix.replacement))
        val cursor = Place(fixed, cursorAfter(seen.selectionEnd, found, fix), original = "")
        return editor.snapshot()?.let(cursor::inside).orEmpty().length
    }

    private fun select(editor: InputConnectionEditor, place: Place, inside: String): Boolean {
        editor.select(place.start, place.start + inside.length)
        return editor.snapshot()?.selectedText() == inside
    }

    private fun finish(editor: InputConnectionEditor?, cursor: Int?, typed: String, placed: Boolean) {
        if (cursor != null) editor?.select(cursor, cursor)
        if (typed.isNotEmpty()) editor?.commitText(typed)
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

/** Where [original] stood: [found] characters into [seen]. */
private class Place(seen: EditorSnapshot, found: Int, val original: String) {
    /** Counted in the whole field. */
    val start = seen.offset + found
    private val before = seen.text.substring(0, found).takeLast(CONTEXT)
    private val after = seen.text.substring(found + original.length).take(CONTEXT)

    /** What now stands where the mistake was, or null when the text around it has changed. */
    fun inside(now: EditorSnapshot): String? {
        val from = start - now.offset
        if (from !in 0..now.text.length || !now.text.substring(0, from).endsWith(before)) return null
        val to = if (after.isEmpty()) now.text.length else now.text.indexOf(after, from)
        return if (to < 0) null else now.text.substring(from, to)
    }

    /** The letters that replaced the selected mistake; the cursor stands right after them. */
    fun typedOver(now: EditorSnapshot): String? = inside(now)?.takeIf {
        it.isNotEmpty() && it != original &&
            now.selectionStart == now.selectionEnd && now.offset + now.selectionEnd == start + it.length
    }
}

/** The letters typed just before or after [replacement] in [written]. */
private fun lettersBeside(replacement: String, written: String): String = when {
    written.endsWith(replacement) -> written.removeSuffix(replacement)
    written.startsWith(replacement) -> written.removePrefix(replacement)
    else -> ""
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
