package com.openwhisper.android.proofread

import com.openwhisper.android.editor.EditableNode
import java.util.concurrent.Executor

/**
 * Checks the focused field once typing pauses, and applies the fixes the user
 * accepts. It reads a field's text only after [onTyped], and never the text of a
 * password or sensitive field. Call it on the main thread.
 */
class ProofreadController(
    private val field: () -> EditableNode?,
    private val proofreader: () -> Proofreader,
    private val background: Executor,
    private val callbacks: Executor,
    /** Runs the task after the delay, replacing the one already waiting. */
    private val afterPause: (delayMs: Long, task: () -> Unit) -> Unit,
    /** Writes the fixes, found in the given text, into the focused field. */
    private val write: (String, List<Fix>) -> Unit,
    private val show: (List<Fix>) -> Unit,
    private val onError: (String) -> Unit,
) {
    var fixes: List<Fix> = emptyList()
        private set

    // Raised by every edit, so the answer for an older text is dropped.
    @Volatile
    private var generation = 0
    private var lastError: String? = null

    fun onTyped(packageName: String) {
        generation += 1
        afterPause(PAUSE_MS) { checkField(packageName) }
    }

    /** Focus or a window moved: drops the fixes the focused field does not have. */
    fun onFieldMayHaveChanged() {
        if (fixes.isEmpty()) return
        // With no field in focus (the screen is off, or a menu is open) nothing shows; they may be back.
        val text = safeText() ?: return
        update(fixes.filter { it.standsIn(text) })
    }

    fun accept(accepted: List<Fix>) {
        val text = safeText() ?: return
        if (!accepted.all { it.standsIn(text) }) return onFieldMayHaveChanged()
        // The other fixes come back at their new places from the check this edit starts.
        generation += 1
        update(emptyList())
        write(text, accepted)
    }

    fun ignore(fix: Fix) {
        background.execute { runCatching { proofreader().ignore(fix.id) } }
        update(fixes - fix)
    }

    fun stop() {
        generation += 1
        afterPause(0) {}
        update(emptyList())
    }

    private fun checkField(packageName: String) {
        val text = safeText()
        if (text.isNullOrBlank()) return update(emptyList())
        val asked = generation
        background.execute {
            // One slow answer must not hold back the mistakes already known.
            val known = answer(asked, text, packageName, knownOnly = true) ?: return@execute
            callbacks.execute { if (asked == generation && known.fixes.isNotEmpty()) update(known.fixes) }
            val proof = answer(asked, text, packageName, knownOnly = false) ?: return@execute
            callbacks.execute { if (asked == generation) finish(proof) }
        }
    }

    /** Null once a newer edit, which has its own check coming, makes this one useless. */
    private fun answer(asked: Int, text: String, packageName: String, knownOnly: Boolean): Proof? {
        if (asked != generation) return null
        return runCatching { proofreader().check(text, packageName, knownOnly) }
            .getOrElse { Proof(emptyList(), it.message ?: it.javaClass.simpleName) }
    }

    private fun finish(proof: Proof) {
        update(proof.fixes)
        // Once for each problem, not after every sentence.
        if (proof.error != null && proof.error != lastError) onError(proof.error)
        lastError = proof.error
    }

    private fun safeText(): String? =
        field()?.takeIf { it.availability.allowsDictation }?.snapshot()?.text

    private fun update(next: List<Fix>) {
        if (next == fixes) return
        fixes = next
        show(next)
    }

    companion object {
        /** The pause OpenProof's desktop app also waits for. */
        const val PAUSE_MS = 900L
    }
}
