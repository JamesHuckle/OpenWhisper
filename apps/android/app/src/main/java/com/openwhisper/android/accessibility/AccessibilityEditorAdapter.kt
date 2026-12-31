package com.openwhisper.android.accessibility

import android.graphics.Rect
import android.os.Build
import android.os.Bundle
import android.view.accessibility.AccessibilityNodeInfo
import android.view.accessibility.AccessibilityNodeInfo.ACTION_SET_TEXT
import com.openwhisper.android.editor.EditableNode
import com.openwhisper.android.editor.EditorAvailability
import com.openwhisper.android.editor.EditorSnapshot

class AccessibilityEditorProvider(
    private val windowRoots: () -> Sequence<AccessibilityNodeInfo>,
) {
    /** The usable editor at [focused], or the first one found by walking the windows in order. */
    fun focusedEditor(focused: AccessibilityNodeInfo?): EditableNode? {
        val node = focused
            ?.takeIf(::isUsableEditor)
            ?: windowRoots()
                .mapNotNull(::findFocusedEditor)
                .firstOrNull()
            ?: return null
        return AccessibilityEditableNode(node)
    }

    /**
     * Depth-first search that looks up each child only when it reaches it, so
     * nothing is fetched after a match or past [MAX_TRAVERSED_NODES].
     */
    private fun findFocusedEditor(root: AccessibilityNodeInfo): AccessibilityNodeInfo? {
        val pendingSiblings = ArrayDeque<Iterator<AccessibilityNodeInfo>>()
        pendingSiblings.addLast(listOf(root).iterator())
        var visited = 0

        while (visited < MAX_TRAVERSED_NODES) {
            val siblings = pendingSiblings.lastOrNull() ?: return null
            if (!siblings.hasNext()) {
                pendingSiblings.removeLast()
                continue
            }
            val node = siblings.next()
            visited += 1
            if (isUsableEditor(node)) return node
            if (visited < MAX_TRAVERSED_NODES) {
                pendingSiblings.addLast(
                    (0 until node.childCount).asSequence().mapNotNull(node::getChild).iterator(),
                )
            }
        }
        return null
    }

    /** The action list is read only for an enabled, focused node that is not editable. */
    private fun isUsableEditor(node: AccessibilityNodeInfo): Boolean =
        node.isEnabled && node.isFocused && acceptsText(node)

    private companion object {
        // A child lookup that misses Android's cache is a slow call into the other app.
        // Real screens hold a few hundred nodes, so this limit still finds the
        // editor while keeping a huge or malformed hierarchy off the main thread.
        const val MAX_TRAVERSED_NODES = 2_000
    }
}

private fun acceptsText(node: AccessibilityNodeInfo): Boolean =
    node.isEditable || node.actionList.any { it.id == ACTION_SET_TEXT }

private class AccessibilityEditableNode(
    private val node: AccessibilityNodeInfo,
) : EditableNode {
    override val availability: EditorAvailability
        get() = EditorAvailability(
            isPassword = node.isPassword || isPasswordInputType(node.inputType),
            isSensitive = Build.VERSION.SDK_INT >= 34 && node.isAccessibilityDataSensitive,
        )

    override fun snapshot() = EditorSnapshot(
        // An empty box reports its grey hint as its text.
        text = if (node.isShowingHintText) "" else node.text?.toString().orEmpty(),
        selectionStart = node.textSelectionStart,
        selectionEnd = node.textSelectionEnd,
    )

    override fun refresh(): Boolean =
        node.refresh() && node.isVisibleToUser && node.isEnabled && acceptsText(node)

    override fun setText(text: String): Boolean {
        val arguments = Bundle().apply {
            putCharSequence(AccessibilityNodeInfo.ACTION_ARGUMENT_SET_TEXT_CHARSEQUENCE, text)
        }
        return node.performAction(ACTION_SET_TEXT, arguments)
    }

    override fun setSelection(cursor: Int): Boolean {
        val arguments = Bundle().apply {
            putInt(AccessibilityNodeInfo.ACTION_ARGUMENT_SELECTION_START_INT, cursor)
            putInt(AccessibilityNodeInfo.ACTION_ARGUMENT_SELECTION_END_INT, cursor)
        }
        return node.performAction(AccessibilityNodeInfo.ACTION_SET_SELECTION, arguments)
    }
}

/**
 * Identifies the field that has input focus: the same field keeps the same key
 * while the user types in it, so its flags can be remembered.
 */
internal fun focusKey(node: AccessibilityNodeInfo): String {
    if (Build.VERSION.SDK_INT >= 33) {
        node.uniqueId?.takeIf { it.isNotBlank() }?.let { return "${node.windowId}|unique:$it" }
    }
    val bounds = Rect().also(node::getBoundsInScreen)
    return listOf(
        node.windowId,
        node.packageName,
        node.viewIdResourceName,
        node.className,
        bounds.flattenToString(),
    ).joinToString("|")
}
