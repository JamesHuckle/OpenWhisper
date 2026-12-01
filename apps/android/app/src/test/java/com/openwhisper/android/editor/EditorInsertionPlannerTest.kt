package com.openwhisper.android.editor

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class EditorInsertionPlannerTest {
    @Test
    fun insertsAtCollapsedCursorWithoutDestroyingExistingText() {
        val result = planInsertion(
            EditorSnapshot(text = "Hello world", selectionStart = 5, selectionEnd = 5),
            transcript = " brave new",
        )

        assertEquals(InsertionPlan("Hello brave new world", cursor = 15), result)
    }

    @Test
    fun replacesOnlyTheSelectedRange() {
        val result = planInsertion(
            EditorSnapshot(text = "Hello old world", selectionStart = 6, selectionEnd = 9),
            transcript = "new",
        )

        assertEquals(InsertionPlan("Hello new world", cursor = 9), result)
    }

    @Test
    fun addsNaturalSpacesAtWordBoundaries() {
        assertEquals(
            InsertionPlan("Hello dictated text", cursor = 19),
            planInsertion(EditorSnapshot("Hello", 5, 5), "dictated text"),
        )
        assertEquals(
            InsertionPlan("Hello brave world", cursor = 12),
            planInsertion(EditorSnapshot("Hello world", 6, 6), "brave"),
        )
    }

    @Test
    fun doesNotAddSpaceBeforeExistingPunctuation() {
        assertEquals(
            InsertionPlan("Hello world.", cursor = 11),
            planInsertion(EditorSnapshot("Hello.", 5, 5), "world"),
        )
    }

    @Test
    fun clampsBrokenSelectionMetadataFromThirdPartyEditors() {
        val result = planInsertion(
            EditorSnapshot(text = "Hi", selectionStart = -1, selectionEnd = 99),
            transcript = " there",
        )

        assertEquals(InsertionPlan("Hi there", cursor = 8), result)
    }

    @Test
    fun replacesASelectionMadeBackwards() {
        assertEquals(
            InsertionPlan("Hello new world", cursor = 9),
            planInsertion(EditorSnapshot("Hello old world", 9, 6), "new"),
        )
    }

    @Test
    fun appendsWhenOnlyOneEndOfTheSelectionIsInTheText() {
        listOf(0 to 3, -1 to 1, 3 to 0, 1 to -1).forEach { (start, end) ->
            assertEquals(
                InsertionPlan("Hi there", cursor = 8),
                planInsertion(EditorSnapshot("Hi", start, end), "there"),
            )
        }
    }

    @Test
    fun emptyTranscriptsAreNoOps() {
        val result = planInsertion(EditorSnapshot("Hello", 5, 5), "  ")
        assertNull(result)
    }
}
