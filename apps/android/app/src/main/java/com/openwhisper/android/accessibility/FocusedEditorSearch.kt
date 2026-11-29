package com.openwhisper.android.accessibility

internal object FocusedEditorSearch {
    /**
     * Depth-first search that pulls each child from [children] only when the
     * search reaches it, so nothing is fetched after a match or past [maxVisited].
     */
    fun <T> find(
        roots: Iterable<T>,
        children: (T) -> Iterable<T>,
        matches: (T) -> Boolean,
        maxVisited: Int,
    ): T? {
        val pendingSiblings = ArrayDeque<Iterator<T>>()
        pendingSiblings.addLast(roots.iterator())
        var visited = 0

        while (visited < maxVisited) {
            val siblings = pendingSiblings.lastOrNull() ?: return null
            if (!siblings.hasNext()) {
                pendingSiblings.removeLast()
                continue
            }
            val node = siblings.next()
            visited += 1
            if (matches(node)) return node
            if (visited < maxVisited) pendingSiblings.addLast(children(node).iterator())
        }
        return null
    }

    /** The children at indexes below [childCount], each looked up only when iterated. */
    fun <T : Any> childrenOnDemand(childCount: Int, child: (Int) -> T?): Iterable<T> =
        (0 until childCount).asSequence().mapNotNull(child).asIterable()
}

internal object EditorNodeEligibility {
    /** [supportsSetText] runs only for an enabled, input-focused node that is not editable. */
    fun isUsable(
        isEnabled: Boolean,
        isInputFocused: Boolean,
        isEditable: Boolean,
        supportsSetText: () -> Boolean,
    ): Boolean = isEnabled &&
        isInputFocused &&
        (isEditable || supportsSetText())
}
