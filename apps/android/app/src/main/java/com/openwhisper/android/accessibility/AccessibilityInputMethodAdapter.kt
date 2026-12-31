package com.openwhisper.android.accessibility

import android.accessibilityservice.AccessibilityService
import android.accessibilityservice.InputMethod
import android.os.Build
import android.text.InputType
import android.view.inputmethod.EditorInfo
import androidx.annotation.RequiresApi
import com.openwhisper.android.editor.EditorAvailability
import com.openwhisper.android.editor.EditorSnapshot
import com.openwhisper.android.editor.InputConnectionEditor

@RequiresApi(Build.VERSION_CODES.TIRAMISU)
class OpenWhisperInputMethod(
    service: AccessibilityService,
    /** Called with true when input moves to another field, false when only the selection moves. */
    private val onEditorStateChanged: (inputChanged: Boolean) -> Unit,
) : InputMethod(service) {
    override fun onStartInput(attribute: EditorInfo, restarting: Boolean) {
        super.onStartInput(attribute, restarting)
        onEditorStateChanged(true)
    }

    override fun onFinishInput() {
        onEditorStateChanged(true)
        super.onFinishInput()
    }

    override fun onUpdateSelection(
        oldSelStart: Int,
        oldSelEnd: Int,
        newSelStart: Int,
        newSelEnd: Int,
        candidatesStart: Int,
        candidatesEnd: Int,
    ) {
        onEditorStateChanged(false)
    }

    fun currentEditor(): InputConnectionEditor? {
        if (!currentInputStarted) return null
        val editorInfo = currentInputEditorInfo ?: return null
        if (editorInfo.inputType == InputType.TYPE_NULL) return null
        val connection = currentInputConnection ?: return null
        return AndroidInputConnectionEditor(
            availability = EditorAvailability(
                isPassword = isPasswordInputType(editorInfo.inputType),
            ),
            connection = connection,
        )
    }

    private companion object {
        const val SURROUNDING_TEXT_LIMIT = 4_096
    }

    private class AndroidInputConnectionEditor(
        override val availability: EditorAvailability,
        private val connection: AccessibilityInputConnection,
    ) : InputConnectionEditor {
        override fun surroundingText(): EditorSnapshot? {
            val surrounding = connection.getSurroundingText(
                SURROUNDING_TEXT_LIMIT,
                SURROUNDING_TEXT_LIMIT,
                0,
            ) ?: return null
            return EditorSnapshot(
                text = surrounding.text.toString(),
                selectionStart = surrounding.selectionStart,
                selectionEnd = surrounding.selectionEnd,
                offset = surrounding.offset.coerceAtLeast(0),
            )
        }

        override fun commitText(text: String): Boolean {
            connection.commitText(text, 1, null)
            return true
        }

        override fun select(start: Int, end: Int) = connection.setSelection(start, end)
    }
}

/** Also true while the password is shown on screen, when [android.view.accessibility.AccessibilityNodeInfo.isPassword] is not. */
internal fun isPasswordInputType(inputType: Int): Boolean {
    val inputClass = inputType and InputType.TYPE_MASK_CLASS
    val variation = inputType and InputType.TYPE_MASK_VARIATION
    return when (inputClass) {
        InputType.TYPE_CLASS_TEXT ->
            variation == InputType.TYPE_TEXT_VARIATION_PASSWORD ||
                variation == InputType.TYPE_TEXT_VARIATION_VISIBLE_PASSWORD ||
                variation == InputType.TYPE_TEXT_VARIATION_WEB_PASSWORD
        InputType.TYPE_CLASS_NUMBER ->
            variation == InputType.TYPE_NUMBER_VARIATION_PASSWORD
        else -> false
    }
}
