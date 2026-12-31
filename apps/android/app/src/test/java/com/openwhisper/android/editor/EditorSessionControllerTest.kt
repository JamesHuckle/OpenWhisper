package com.openwhisper.android.editor

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class EditorSessionControllerTest {
    private var node: FakeEditableNode? = null
    private var connection: FakeInputConnectionEditor? = null

    private val controller = EditorSessionController(
        accessibility = { node },
        inputConnection = { connection },
    )

    // Which field receives the transcript

    @Test
    fun writesIntoTheFieldFocusedAtTheEndWhereverDictationStarted() {
        val started = FakeEditableNode(EditorSnapshot("One", 3, 3))
        node = started
        assertTrue(controller.begin())

        val focused = FakeEditableNode(EditorSnapshot("Two", 3, 3))
        node = focused
        assertEquals(EditorCommitResult.Committed, controller.commit("words"))
        assertEquals("Two words", focused.setTextValue)
        assertNull(started.setTextValue)

        val typedInto = FakeInputConnectionEditor(EditorSnapshot("Three", 5, 5))
        node = null
        connection = typedInto
        assertEquals(EditorCommitResult.Committed, controller.commit("words"))
        assertEquals(" words", typedInto.committedText)
    }

    @Test
    fun writesBesideTextTypedWhileRecording() {
        node = FakeEditableNode(EditorSnapshot("One", 3, 3))
        assertTrue(controller.begin())

        val typed = FakeEditableNode(EditorSnapshot("One plus typing", 15, 15))
        node = typed
        assertEquals(EditorCommitResult.Committed, controller.commit("dictated"))
        assertEquals("One plus typing dictated", typed.setTextValue)
    }

    @Test
    fun writesIntoTheStartingFieldWhenNothingIsFocusedAnyMore() {
        val started = FakeEditableNode(EditorSnapshot("One", 3, 3))
        node = started
        assertTrue(controller.begin())

        node = null
        assertEquals(EditorCommitResult.Committed, controller.commit("words"))
        assertEquals("One words", started.setTextValue)
    }

    @Test
    fun reportsNoFieldOnceTheStartingFieldHasLeftTheScreen() {
        val started = FakeEditableNode(EditorSnapshot("One", 3, 3), onScreen = false)
        node = started
        assertTrue(controller.begin())

        node = null
        assertEquals(EditorCommitResult.NoField, controller.commit("words"))
        assertNull(started.setTextValue)
    }

    @Test
    fun aNewDictationForgetsTheEarlierStartingField() {
        val earlier = FakeEditableNode(EditorSnapshot("One", 3, 3))
        node = earlier
        assertTrue(controller.begin())

        node = null
        connection = FakeInputConnectionEditor(EditorSnapshot("Two", 3, 3))
        assertTrue(controller.begin())
        connection = null
        assertEquals(EditorCommitResult.NoField, controller.commit("words"))
        assertNull(earlier.setTextValue)
    }

    // Password and sensitive fields

    @Test
    fun neverStartsInOrWritesToOrReadsAPasswordOrSensitiveField() {
        for (flags in listOf(EditorAvailability(isPassword = true), EditorAvailability(isSensitive = true))) {
            val safeNode = FakeEditableNode(EditorSnapshot("One", 3, 3))
            val safeConnection = FakeInputConnectionEditor(EditorSnapshot("One", 3, 3))
            val guardedNode = FakeEditableNode(EditorSnapshot("One", 3, 3), flags)
            val guardedConnection = FakeInputConnectionEditor(EditorSnapshot("One", 3, 3), flags)

            // One protected answer is enough, whichever channel gives it.
            for ((shownNode, shownConnection) in listOf(
                guardedNode to null,
                null to guardedConnection,
                guardedNode to safeConnection,
                safeNode to guardedConnection,
            )) {
                node = shownNode
                connection = shownConnection
                assertFalse(controller.begin())

                node = FakeEditableNode(EditorSnapshot("Start", 5, 5))
                connection = null
                assertTrue(controller.begin())
                node = shownNode
                connection = shownConnection
                assertEquals(EditorCommitResult.ProtectedField, controller.commit("secret"))
            }
            for (field in listOf(safeNode, guardedNode)) assertNull(field.setTextValue)
            for (field in listOf(safeConnection, guardedConnection)) assertNull(field.committedText)
            assertEquals(0, guardedNode.textReads)
            assertEquals(0, guardedConnection.textReads)
        }
    }

    @Test
    fun neverWritesToAStartingFieldThatBecameAPassword() {
        val started = FakeEditableNode(EditorSnapshot("One", 3, 3))
        node = started
        assertTrue(controller.begin())

        node = null
        started.availability = EditorAvailability(isPassword = true)
        assertEquals(EditorCommitResult.ProtectedField, controller.commit("secret"))
        assertNull(started.setTextValue)
    }

    // How the transcript is written

    @Test
    fun typesOnlyTheNewTextThroughTheKeyboardConnectionWhenBothAreAvailable() {
        val both = FakeEditableNode(EditorSnapshot("Hello old world", 6, 9))
        val typedInto = FakeInputConnectionEditor(EditorSnapshot("Hello old world", 6, 9))
        node = both
        connection = typedInto

        assertTrue(controller.begin())
        assertEquals(EditorCommitResult.Committed, controller.commit("new"))
        assertEquals("new", typedInto.committedText)
        assertNull(both.setTextValue)
    }

    @Test
    fun replacesTheTextAndMovesTheCursorAfterTheTranscriptWithoutAUsableConnection() {
        for (unusable in listOf(null, FakeInputConnectionEditor(null), FakeInputConnectionEditor(EditorSnapshot("Hi", -1, -1)))) {
            val field = FakeEditableNode(EditorSnapshot("Hello world", 5, 5))
            node = field
            connection = unusable

            assertTrue(controller.begin())
            assertEquals(EditorCommitResult.Committed, controller.commit("brave"))
            assertEquals("Hello brave world", field.setTextValue)
            assertEquals("Hello brave".length, field.selectionValue)
            assertNull(unusable?.committedText)
        }
    }

    @Test
    fun reportsFieldsThatCannotBeReadOrWritten() {
        connection = FakeInputConnectionEditor(EditorSnapshot("text", -1, -1))
        assertFalse(controller.begin())

        connection = null
        node = FakeEditableNode(EditorSnapshot("Hello", 5, 5), acceptSetText = false)
        assertTrue(controller.begin())
        assertEquals(EditorCommitResult.Unsupported, controller.commit("world"))
    }

    @Test
    fun commitsABlankTranscriptWithoutWriting() {
        val field = FakeEditableNode(EditorSnapshot("Hi", 2, 2))
        node = field
        assertTrue(controller.begin())
        assertEquals(EditorCommitResult.Committed, controller.commit("  "))
        assertNull(field.setTextValue)
        assertNull(field.selectionValue)
    }
}

private class FakeEditableNode(
    private val value: EditorSnapshot,
    override var availability: EditorAvailability = EditorAvailability(),
    private val acceptSetText: Boolean = true,
    private val onScreen: Boolean = true,
) : EditableNode {
    var textReads = 0
    var setTextValue: String? = null
    var selectionValue: Int? = null

    override fun snapshot(): EditorSnapshot {
        textReads += 1
        return value
    }

    override fun refresh(): Boolean = onScreen

    override fun setText(text: String): Boolean {
        if (!acceptSetText) return false
        setTextValue = text
        return true
    }

    override fun setSelection(cursor: Int): Boolean {
        selectionValue = cursor
        return true
    }
}

private class FakeInputConnectionEditor(
    private val value: EditorSnapshot?,
    override val availability: EditorAvailability = EditorAvailability(),
) : InputConnectionEditor {
    var textReads = 0
    var committedText: String? = null

    override fun surroundingText(): EditorSnapshot? {
        textReads += 1
        return value
    }

    override fun commitText(text: String): Boolean {
        committedText = text
        return true
    }

    override fun select(start: Int, end: Int) = throw AssertionError("dictation never moves the selection")
}
