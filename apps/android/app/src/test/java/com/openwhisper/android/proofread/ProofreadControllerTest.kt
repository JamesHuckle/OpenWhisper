package com.openwhisper.android.proofread

import com.openwhisper.android.editor.EditableNode
import com.openwhisper.android.editor.EditorAvailability
import com.openwhisper.android.editor.EditorSnapshot
import java.util.concurrent.Executor
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class ProofreadControllerTest {
    private class Field(var text: String, override var availability: EditorAvailability = EditorAvailability()) : EditableNode {
        var reads = 0
        override val stableId = "field"
        override fun snapshot() = EditorSnapshot(text, text.length, text.length).also { reads += 1 }
        override fun setText(text: String) = true.also { this.text = text }
        override fun setSelection(cursor: Int) = true
    }

    private val field = Field("She go to work.")
    private val checked = mutableListOf<String>()
    private val ignored = mutableListOf<String>()
    private val errors = mutableListOf<String>()
    private var shown = emptyList<Fix>()
    private val everShown = mutableListOf<List<Fix>>()
    private val writer = FixWriter({ field }, { null }, { _, task -> task() }, {}, { errors += "unplaced" })
    private var answer = Proof(listOf(GO))
    private var known = Proof(emptyList())
    private var waiting: (() -> Unit)? = null
    private val backgroundWork = ArrayDeque<Runnable>()
    private val controller = ProofreadController(
        field = { field },
        proofreader = {
            object : Proofreader {
                override fun check(text: String, packageName: String, knownOnly: Boolean): Proof {
                    if (knownOnly) return known
                    checked += text
                    return answer
                }
                override fun ignore(id: String) { ignored += id }
            }
        },
        background = Executor { backgroundWork += it },
        callbacks = Executor { it.run() },
        afterPause = { _, task -> waiting = task },
        write = { text, fixes -> writer.write(text, fixes) },
        show = { shown = it; everShown += it },
        onError = { errors += it },
    )

    private fun typeAndPause() {
        controller.onTyped("com.example")
        waiting?.invoke()
    }

    private fun finishChecks() {
        while (backgroundWork.isNotEmpty()) backgroundWork.removeFirst().run()
    }

    @Test
    fun typingThenPausingShowsTheMistakeAndAcceptingFixesTheText() {
        controller.onTyped("com.example")
        assertTrue("nothing is read while typing", field.reads == 0)
        waiting?.invoke()
        finishChecks()
        assertEquals(listOf(GO), shown)
        controller.accept(shown)
        assertEquals("She goes to work.", field.text)
        assertEquals(emptyList<Fix>(), shown)
    }

    @Test
    fun aPasswordOrSensitiveFieldIsNeverReadOrChecked() {
        for (unsafe in listOf(EditorAvailability(isPassword = true), EditorAvailability(isSensitive = true))) {
            field.availability = unsafe
            typeAndPause()
            finishChecks()
        }
        assertEquals(0, field.reads)
        assertEquals(emptyList<String>(), checked)
    }

    @Test
    fun theAnswerForATextTypedOverIsDropped() {
        typeAndPause()
        controller.onTyped("com.example")
        finishChecks()
        assertEquals(emptyList<String>(), checked)
        assertEquals(emptyList<Fix>(), shown)
    }

    @Test
    fun anotherFieldDropsTheFixes() {
        typeAndPause()
        finishChecks()
        field.text = "Something else entirely."
        controller.onFieldMayHaveChanged()
        assertEquals(emptyList<Fix>(), shown)
    }

    @Test
    fun acceptingAFixWhoseTextChangedLeavesTheFieldAlone() {
        typeAndPause()
        finishChecks()
        field.text = "He went to work."
        controller.accept(listOf(GO))
        assertEquals("He went to work.", field.text)
    }

    @Test
    fun ignoringRemembersTheFixAndHidesIt() {
        typeAndPause()
        finishChecks()
        controller.ignore(GO)
        finishChecks()
        assertEquals(listOf("go"), ignored)
        assertEquals(emptyList<Fix>(), shown)
    }

    @Test
    fun aRepeatedProblemIsShownOnce() {
        answer = Proof(emptyList(), "no connection")
        repeat(3) { typeAndPause(); finishChecks() }
        assertEquals(listOf("no connection"), errors)
    }

    @Test
    fun mistakesAlreadyKnownShowBeforeTheSlowAnswer() {
        val slow = GO.copy(id = "slow")
        known = Proof(listOf(GO))
        answer = Proof(listOf(GO, slow))
        typeAndPause()
        finishChecks()
        assertEquals(listOf(listOf(GO), listOf(GO, slow)), everShown)
    }

    @Test
    fun theFixesWaitWhileNoFieldHasFocus() {
        typeAndPause()
        finishChecks()
        field.availability = EditorAvailability(isPassword = true)
        controller.onFieldMayHaveChanged()
        assertEquals(listOf(GO), shown)
    }

    @Test
    fun theEnginesJsonIsRead() {
        val json = """{"fixes":[{"id":"go","start":4,"end":6,"original":"go","replacement":"goes","message":"Grammar"}],"error":null}"""
        assertEquals(Proof(listOf(GO)), parseProof(json))
        assertEquals("no key", parseProof("""{"fixes":[],"error":"no key"}""").error)
    }

    private companion object {
        val GO = Fix("go", 4, 6, "go", "goes", "Grammar")
    }
}
