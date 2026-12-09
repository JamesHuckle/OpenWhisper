package com.openwhisper.android.accessibility

import android.view.accessibility.AccessibilityNodeInfo
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class AccessibilityEditorProviderTest {
    private val fetchedWindows = mutableListOf<String>()
    private var childLookups = 0
    private var actionListReads = 0

    @Test
    fun usesTheFocusedFieldWithoutFetchingAnyWindow() {
        val focused = TestNode("focused", isEditor = true)

        assertEquals("focused", findEditor(focused, TestNode("window", isEditor = true)))
        assertEquals(emptyList<String>(), fetchedWindows)
    }

    @Test
    fun fetchesNoWindowAfterTheFirstOneWithAnEditor() {
        val first = TestNode("first", listOf(TestNode("first editor", isEditor = true)))
        val second = TestNode("second", listOf(TestNode("second editor", isEditor = true)))

        assertEquals("first editor", findEditor(TestNode("not an editor"), first, second))
        assertEquals(listOf("first"), fetchedWindows)
    }

    @Test
    fun findsAnEditorInALaterWindow() {
        val first = TestNode("first", listOf(TestNode("toolbar")))
        val second = TestNode("second", listOf(TestNode("second editor", isEditor = true)))

        assertEquals("second editor", findEditor(null, first, second))
        assertEquals(listOf("first", "second"), fetchedWindows)
    }

    @Test
    fun limitsTheSearchOfEachWindowSeparately() {
        val editor = TestNode("editor", isEditor = true)
        val rows = List(1_998) { TestNode("row") }
        val editorIsNode2000 = TestNode("window", rows + editor)
        val editorIsNode2001 = TestNode("window", rows + TestNode("row") + editor)

        assertNull(findEditor(null, editorIsNode2001))
        assertEquals(1_999, childLookups)
        assertEquals("editor", findEditor(null, editorIsNode2001, editorIsNode2000))
    }

    @Test
    fun searchesDepthFirstAndLooksUpNoChildAfterTheEditor() {
        val nested = TestNode("container", listOf(TestNode("nested editor", isEditor = true)))
        val later = listOf(TestNode("later editor", isEditor = true)) + List(3_000) { TestNode("row") }

        assertEquals("nested editor", findEditor(null, TestNode("window", listOf(nested) + later)))
        assertEquals(2, childLookups)
    }

    @Test
    fun readsTheActionsOnlyOfAnEnabledFocusedFieldThatIsNotEditable() {
        assertNull(findEditor(TestNode("disabled", isEditor = true, isEnabled = false)))
        assertNull(findEditor(TestNode("unfocused", isEditor = true, isFocused = false)))
        assertEquals("editable", findEditor(TestNode("editable", isEditor = true)))
        assertEquals(0, actionListReads)

        // Android's unit-test stubs give every action id 0, so none offers set-text here.
        assertNull(findEditor(TestNode("custom", isFocused = true)))
        assertEquals(1, actionListReads)
    }

    /** The text of the editor found, fetching each of [windowRoots] as the service does. */
    private fun findEditor(focused: TestNode?, vararg windowRoots: TestNode): String? =
        AccessibilityEditorProvider(
            windowRoots = { windowRoots.asSequence().onEach { fetchedWindows += it.text } },
        ).focusedEditor(focused)?.snapshot()?.text

    private inner class TestNode(
        private val name: String,
        private val children: List<TestNode> = emptyList(),
        private val isEditor: Boolean = false,
        private val isFocused: Boolean = isEditor,
        private val isEnabled: Boolean = true,
    ) : AccessibilityNodeInfo() {
        override fun isEnabled() = isEnabled
        override fun isFocused() = isFocused
        override fun isEditable() = isEditor
        override fun getText() = name
        override fun getChildCount() = children.size
        override fun getChild(index: Int) = children[index].also { childLookups += 1 }
        override fun getActionList() = mutableListOf<AccessibilityAction>().also { actionListReads += 1 }
    }
}
