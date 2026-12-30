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
    /**
     * The mistakes in [text]'s finished sentences, for the app called [packageName].
     * With [knownOnly] just those in sentences already checked, at once.
     */
    fun check(text: String, packageName: String, knownOnly: Boolean = false): Proof

    /** Never shows the fix with this [id] again. */
    fun ignore(id: String)
}

/** Whether [fix]'s mistake still stands where it was found. */
fun Fix.standsIn(text: String): Boolean = end <= text.length && text.substring(start, end) == original
