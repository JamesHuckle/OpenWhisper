package com.openwhisper.android.proofread

import com.openwhisper.android.editor.EditorAvailability
import com.openwhisper.android.editor.EditorSnapshot
import com.openwhisper.android.editor.InputConnectionEditor
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class FixWriterTest {
    /** A field as its input connection sees it. Its text begins [offset] characters into the whole. */
    private open class Connection(var text: String, private val offset: Int = 0) : InputConnectionEditor {
        var selection = text.length to text.length
        var ignoresSelecting = false
        override val availability = EditorAvailability()
        override fun surroundingText() = EditorSnapshot(text, selection.first, selection.second, offset)
        override fun select(start: Int, end: Int) {
            if (!ignoresSelecting) selection = start - offset to end - offset
        }
        /** Letters a slow phone delivers on the nth reading (from 1) after the mistake is selected. */
        var lateLetters: Pair<Int, String>? = null
        private var readings = 0
        override fun snapshot(): EditorSnapshot {
            val (reading, letters) = lateLetters ?: return surroundingText()
            if (selection.first != selection.second || readings > 0) readings += 1
            if (readings == reading) {
                lateLetters = null
                commitText(letters)
            }
            return surroundingText()
        }
        override fun commitText(text: String): Boolean {
            this.text = this.text.replaceRange(selection.first, selection.second, text)
            selection = (selection.first + text.length).let { it to it }
            return true
        }
    }

    private var unplaced = 0
    private var typingBlocked = false
    private var typedBeforeTheBlockWorks: String? = null

    @After
    fun typingWorksAgain() = assertFalse(typingBlocked)

    private fun write(connection: Connection, accessibilityText: String, vararg fixes: Fix) =
        FixWriter(
            field = { throw AssertionError("the whole text is never written") },
            connection = { connection },
            afterDelay = { _, task ->
                assertTrue("a letter typed while a mistake is selected would replace it", typingBlocked)
                typedBeforeTheBlockWorks?.let(connection::commitText)
                typedBeforeTheBlockWorks = null
                task()
            },
            blockTyping = { typingBlocked = it },
            onUnplaced = { unplaced += 1 },
        ).write(accessibilityText, fixes.toList())

    private fun fix(text: String, original: String, replacement: String, from: Int = 0): Fix {
        val start = text.indexOf(original, from)
        return Fix(original, start, start + original.length, original, replacement, "Grammar")
    }

    @Test
    fun aWebPagesEmptyLineAndBulletDoNotShiftTheFixOrTheCursor() {
        // Chrome's accessibility text has no empty line, and marks the list item.
        val accessibility = "Bold words.\n• Last line. The dogs is asleep. Yest"
        val connection = Connection("Bold words.\n\nLast line. The dogs is asleep. Yest")
        write(connection, accessibility, fix(accessibility, "is", "are"))
        assertEquals("Bold words.\n\nLast line. The dogs are asleep. Yest", connection.text)
        assertEquals("typing goes on where it was", connection.text.length to connection.text.length, connection.selection)
        assertEquals(0, unplaced)
    }

    @Test
    fun theSameWordEarlierInTheTextIsLeftAlone() {
        val text = "It is fine. The dogs is asleep. This is it."
        val connection = Connection(text)
        write(connection, text, fix(text, "is", "are", from = 15))
        assertEquals("It is fine. The dogs are asleep. This is it.", connection.text)
    }

    @Test
    fun aLetterTypedRightAfterAcceptLandsAtTheCursorAndOverwritesNothing() {
        val text = "She go home. Tomo"
        val connection = Connection(text)
        typedBeforeTheBlockWorks = "r"
        write(connection, text, fix(text, "go", "goes"))
        assertEquals("She goes home. Tomor", connection.text)
        assertEquals(connection.text.length, connection.selection.second)
    }

    @Test
    fun aLetterDeliveredLateOverASelectedMistakeGoesBackToTheCursor() {
        // 1: before the app reads the selection. 2: after the fix is written.
        for (reading in 1..2) {
            val text = "She go home. My dog bark. Tomor"
            val connection = Connection(text)
            connection.lateLetters = reading to "r"
            write(connection, text, fix(text, "go", "goes"), fix(text, "bark", "barks"))
            assertEquals("She goes home. My dog barks. Tomorr", connection.text)
            assertEquals(connection.text.length, connection.selection.second)
        }
        assertEquals(0, unplaced)
    }

    @Test
    fun aLetterBetweenTheCheckAndTheWriteGoesBackToTheCursor() {
        // The film of 30 Dec 2026: "bark" was still selected when checked, then came "r", then "barks".
        val text = "My dog bark. Tomor"
        val connection = object : Connection(text) {
            private var late: String? = "r"
            override fun commitText(text: String): Boolean {
                late?.let { late = null; super.commitText(it) }
                return super.commitText(text)
            }
        }
        write(connection, text, fix(text, "bark", "barks"))
        assertEquals("My dog barks. Tomorr", connection.text)
    }

    @Test
    fun aLetterThatReachesTheCursorJustBeforeTheMistakeIsSelectedStaysBehindTheCursor() {
        // Emulator, 30 Dec 2026: the cursor went back to "Tomor|r", so the "w" gave "Tomorwr".
        // With a second letter, that one replaces the selected mistake.
        for ((overTheMistake, end) in listOf("" to "Tomorr", "o" to "Tomorro")) {
            val text = "She go home. My dog bark. Tomor"
            val connection = object : Connection(text) {
                private var late: String? = "r"
                override fun select(start: Int, end: Int) {
                    val first = late?.also { late = null; commitText(it) } != null
                    super.select(start, end)
                    if (first && overTheMistake.isNotEmpty()) commitText(overTheMistake)
                }
            }
            write(connection, text, fix(text, "go", "goes"), fix(text, "bark", "barks"))
            assertEquals("She goes home. My dog barks. $end", connection.text)
            assertEquals(connection.text.length to connection.text.length, connection.selection)
        }
        assertEquals(0, unplaced)
    }

    @Test
    fun aLetterThatLandsBesideAFixJustBeforeTheNextOneGoesBackToTheCursor() {
        // Emulator, 31 Dec 2026: the "r" came 27 ms after "barks" was written and read back.
        val text = "She go home. My dog bark. Tomor"
        val connection = object : Connection(text) {
            private var late: String? = "r"
            override fun select(start: Int, end: Int) {
                if (start == text.indexOf("go")) late?.let { late = null; commitText(it) }
                super.select(start, end)
            }
        }
        write(connection, text, fix(text, "go", "goes"), fix(text, "bark", "barks"))
        assertEquals("She goes home. My dog barks. Tomorr", connection.text)
        assertEquals(connection.text.length to connection.text.length, connection.selection)
        assertEquals(0, unplaced)
    }

    @Test
    fun severalFixesAreAllWritten() {
        val text = "I has two apple. He dont know."
        val connection = Connection(text)
        write(connection, text, fix(text, "has", "have"), fix(text, "apple", "apples"), fix(text, "dont", "doesn't"))
        assertEquals("I have two apples. He doesn't know.", connection.text)
        assertEquals(connection.text.length, connection.selection.second)
    }

    @Test
    fun aLongFieldIsSelectedByItsPlaceInTheWhole() {
        val text = "She go to work."
        val connection = Connection(text, offset = 9_000)
        write(connection, text, fix(text, "go", "goes"))
        assertEquals("She goes to work.", connection.text)
    }

    @Test
    fun aFixThatCannotBePlacedChangesNothing() {
        val text = "She go to work."
        val stubborn = Connection(text).apply { ignoresSelecting = true }
        write(stubborn, text, fix(text, "go", "goes"))
        val different = Connection("She will go to work and go home.")
        write(different, text, fix(text, "go", "goes"))
        assertEquals(text, stubborn.text)
        assertEquals("She will go to work and go home.", different.text)
        assertEquals(2, unplaced)
    }

    @Test
    fun aPlaceMustAlsoMatchWhatFollows() {
        val text = "She go to work."
        assertEquals(4, sameOccurrence(fix(text, "go", "goes"), text, "She go\u00A0to work."))
        assertNull(sameOccurrence(fix(text, "go", "goes"), text, "She go home now."))
    }
}
