package com.openwhisper.android.proofread

/** One spelling or grammar fix: [replacement] for [original], at [start] until [end] in the checked text. */
data class Fix(
    val id: String,
    val start: Int,
    val end: Int,
    val original: String,
    val replacement: String,
    val message: String,
)

data class Proof(val fixes: List<Fix>, val error: String? = null)

/** Both calls block; run them off the main thread. */
interface Proofreader {
    /** The mistakes in [text]'s finished sentences, for the app called [packageName]. */
    fun check(text: String, packageName: String): Proof

    /** Never shows the fix with this [id] again. */
    fun ignore(id: String)
}

/** Whether [fix]'s mistake still stands where it was found. */
fun Fix.standsIn(text: String): Boolean = end <= text.length && text.substring(start, end) == original

/** One replacement in a field's text: [text] for the characters from [start] until [end]. */
data class Replacement(val start: Int, val end: Int, val original: String, val text: String)

/** Joins [fixes] into the one replacement that spans them all, leaving the text between as it is. */
fun joinFixes(text: String, fixes: List<Fix>): Replacement? {
    val ordered = fixes.sortedBy(Fix::start)
    val start = ordered.firstOrNull()?.start ?: return null
    val joined = StringBuilder()
    var copied = start
    for (fix in ordered) {
        if (fix.start < copied || !fix.standsIn(text)) return null
        joined.append(text, copied, fix.start).append(fix.replacement)
        copied = fix.end
    }
    return Replacement(start, copied, text.substring(start, copied), joined.toString())
}

/** Where a cursor at [cursor] belongs once [replacement] is made. */
fun cursorAfter(cursor: Int, replacement: Replacement): Int = when {
    cursor <= replacement.start -> cursor
    cursor >= replacement.end -> cursor + replacement.text.length - (replacement.end - replacement.start)
    else -> replacement.start + replacement.text.length
}
