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
    /** Makes the replacement in the focused field. */
    private val replace: (Replacement) -> Unit,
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
        val text = safeText()
        update(fixes.filter { text != null && it.standsIn(text) })
    }

    fun accept(accepted: List<Fix>) {
        val text = safeText()
        val replacement = text?.let { joinFixes(it, accepted) }
        if (replacement == null) {
            onFieldMayHaveChanged()
            return
        }
        // The other fixes come back at their new places from the check this edit starts.
        generation += 1
        update(emptyList())
        replace(replacement)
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
            // A newer edit has its own check coming.
            if (asked != generation) return@execute
            val proof = runCatching { proofreader().check(text, packageName) }
                .getOrElse { Proof(emptyList(), it.message ?: it.javaClass.simpleName) }
            callbacks.execute {
                if (asked == generation) {
                    update(proof.fixes)
                    // Once for each problem, not after every sentence.
                    if (proof.error != null && proof.error != lastError) onError(proof.error)
                    lastError = proof.error
                }
            }
        }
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
