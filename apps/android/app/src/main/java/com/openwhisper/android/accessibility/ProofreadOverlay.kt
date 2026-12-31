package com.openwhisper.android.accessibility

import android.content.Context
import android.content.res.Configuration
import android.graphics.Color
import android.graphics.PixelFormat
import android.graphics.Typeface
import android.graphics.drawable.GradientDrawable
import android.graphics.drawable.InsetDrawable
import android.text.SpannableStringBuilder
import android.text.Spanned
import android.text.style.StrikethroughSpan
import android.text.style.StyleSpan
import android.util.Log
import android.view.Gravity
import android.view.View
import android.view.WindowManager
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import com.openwhisper.android.R
import com.openwhisper.android.dp
import com.openwhisper.android.overlay.OverlayKeyGeometry
import com.openwhisper.android.overlay.ScreenPoint
import com.openwhisper.android.proofread.Fix

/**
 * The number of mistakes in the top half of the microphone key, so it covers no letter. Tapping it lists the
 * fixes above the field being typed in, each with Accept and Ignore.
 */
class ProofreadOverlay(
    private val context: Context,
    private val windowManager: WindowManager,
    private val onAccept: (List<Fix>) -> Unit,
    private val onIgnore: (Fix) -> Unit,
    /** The top edge of the focused field on the screen. */
    private val fieldTop: () -> Int?,
) {
    private var fixes = emptyList<Fix>()
    private var listOpen = false
    // Where the key and the keyboard were last placed; null while the key is hidden.
    private var anchor: Anchor? = null

    private val badge = OverlayWindow(windowManager, TextView(context).apply {
        id = R.id.overlay_fix_count
        gravity = Gravity.CENTER
        textSize = 12f
        typeface = Typeface.DEFAULT_BOLD
        setTextColor(Color.WHITE)
        background = InsetDrawable(rounded(Color.rgb(199, 53, 77), 11), dp(1))
        setOnClickListener { toggleList() }
    })
    private val rows = LinearLayout(context).apply { orientation = LinearLayout.VERTICAL }
    private val list = OverlayWindow(windowManager, ScrollView(context).apply {
        id = R.id.overlay_fix_list
        addView(rows)
    })

    private val touchBlocker = OverlayWindow(windowManager, View(context))
    var blocksTouches = false
        private set

    /** Swallows every touch on the screen while [blocked]. */
    fun blockTouches(blocked: Boolean) {
        blocksTouches = blocked
        val whole = WindowManager.LayoutParams.MATCH_PARENT
        if (blocked) touchBlocker.show(0, 0, whole, whole) else touchBlocker.hide()
    }

    fun show(fixes: List<Fix>) {
        this.fixes = fixes
        if (fixes.isEmpty()) listOpen = false
        draw()
    }

    /** Follows the microphone [key], [keyWidth] wide, and the [keyboardTop]; a null key hides everything. */
    fun place(key: ScreenPoint?, keyWidth: Int, keyboardTop: Int, displayWidth: Int) {
        val next = key?.let { Anchor(it, keyWidth, keyboardTop, displayWidth) }
        if (next == anchor) return
        anchor = next
        if (next == null) {
            if (listOpen) Log.i("OpenWhisperProofread", "The list closed: the microphone key is hidden")
            listOpen = false
        }
        draw()
    }

    fun hide() {
        blockTouches(false)
        place(null, 0, 0, 0)
    }

    private fun toggleList() {
        listOpen = !listOpen
        draw()
    }

    private fun draw() {
        val anchor = anchor
        if (anchor == null || fixes.isEmpty()) {
            badge.hide()
            list.hide()
            return
        }
        val size = dp(BADGE_DP)
        (badge.view as TextView).text = if (fixes.size > 9) "9+" else fixes.size.toString()
        badge.view.contentDescription =
            context.resources.getQuantityString(R.plurals.mistakes_found, fixes.size, fixes.size)
        badge.show(
            x = (anchor.key.x + (anchor.keyWidth - size) / 2).coerceAtLeast(0),
            y = anchor.key.y,
            width = size,
            height = size,
        )
        if (!listOpen) {
            list.hide()
            return
        }
        fillRows()
        val margin = dp(8)
        val width = anchor.displayWidth - 2 * margin
        rows.measure(
            View.MeasureSpec.makeMeasureSpec(width, View.MeasureSpec.EXACTLY),
            View.MeasureSpec.makeMeasureSpec(0, View.MeasureSpec.UNSPECIFIED),
        )
        // Above the field, unless the field is so tall that the list must cover part of it.
        val bottom = fieldTop()?.takeIf { it in anchor.keyboardTop / 2..anchor.keyboardTop } ?: anchor.keyboardTop
        val height = rows.measuredHeight.coerceAtMost((bottom * MAX_LIST_SHARE).toInt())
        list.view.background = rounded(colors().background, 14, colors().border)
        list.view.clipToOutline = true
        list.view.elevation = dp(8).toFloat()
        list.show(margin, bottom - height - margin, width, height)
    }

    private fun fillRows() {
        rows.removeAllViews()
        val all = fixes
        rows.addView(row().apply {
            addView(label(context.resources.getQuantityString(R.plurals.mistakes_found, all.size, all.size), bold = true), stretch())
            if (all.size > 1) addView(action(R.string.accept_all) { onAccept(all) })
            addView(action(R.string.close_fixes) { toggleList() })
        })
        all.forEach { fix ->
            rows.addView(row().apply {
                addView(label(fixText(fix)), stretch())
                addView(action(R.string.ignore_fix) { onIgnore(fix) }.apply { setTextColor(colors().quiet) })
                addView(action(R.string.accept_fix) { onAccept(listOf(fix)) })
            })
        }
    }

    /** "go → goes", with the mistake struck out. A removed or added word shows just the one side. */
    private fun fixText(fix: Fix) = SpannableStringBuilder().apply {
        append(fix.original, StrikethroughSpan(), Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
        if (fix.original.isNotBlank()) append(" → ")
        append(fix.replacement.ifBlank { context.getString(R.string.remove_word) }, StyleSpan(Typeface.BOLD), Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
    }

    private fun row() = LinearLayout(context).apply {
        orientation = LinearLayout.HORIZONTAL
        gravity = Gravity.CENTER_VERTICAL
        minimumHeight = dp(48)
        setPadding(dp(14), 0, dp(4), 0)
    }

    private fun stretch() = LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f)

    private fun label(text: CharSequence, bold: Boolean = false) = TextView(context).apply {
        this.text = text
        textSize = 16f
        if (bold) typeface = Typeface.DEFAULT_BOLD
        setTextColor(colors().text)
        setPadding(0, dp(8), 0, dp(8))
    }

    private fun action(text: Int, onClick: () -> Unit) = TextView(context).apply {
        setText(text)
        textSize = 15f
        typeface = Typeface.DEFAULT_BOLD
        gravity = Gravity.CENTER
        minHeight = dp(48)
        setTextColor(colors().accent)
        setPadding(dp(10), 0, dp(10), 0)
        setOnClickListener { onClick() }
    }

    private fun rounded(color: Int, radiusDp: Int, border: Int? = null) = GradientDrawable().apply {
        cornerRadius = dp(radiusDp).toFloat()
        setColor(color)
        if (border != null) setStroke(dp(1).coerceAtLeast(1), border)
    }

    private fun dp(value: Int) = context.dp(value)

    private fun colors(): Colors {
        val night = context.resources.configuration.uiMode and Configuration.UI_MODE_NIGHT_MASK
        return if (night == Configuration.UI_MODE_NIGHT_YES) DARK else LIGHT
    }

    private data class Colors(val background: Int, val text: Int, val quiet: Int, val accent: Int, val border: Int)

    private data class Anchor(
        val key: ScreenPoint,
        val keyWidth: Int,
        val keyboardTop: Int,
        val displayWidth: Int,
    )

    private companion object {
        const val BADGE_DP = OverlayKeyGeometry.HEIGHT_DP / 2
        const val MAX_LIST_SHARE = 0.45f
        val LIGHT = Colors(Color.WHITE, Color.rgb(25, 25, 32), Color.rgb(96, 96, 108), Color.rgb(78, 79, 207), Color.rgb(216, 217, 226))
        val DARK = Colors(Color.rgb(44, 44, 50), Color.rgb(240, 240, 245), Color.rgb(178, 178, 190), Color.rgb(195, 196, 255), Color.rgb(94, 94, 102))
    }
}

/** One accessibility overlay window that never takes the keyboard's focus. */
private class OverlayWindow(private val windowManager: WindowManager, val view: View) {
    private var attached = false

    fun show(x: Int, y: Int, width: Int, height: Int) {
        val layout = WindowManager.LayoutParams(
            width,
            height,
            x,
            y,
            WindowManager.LayoutParams.TYPE_ACCESSIBILITY_OVERLAY,
            WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE or
                WindowManager.LayoutParams.FLAG_NOT_TOUCH_MODAL or
                WindowManager.LayoutParams.FLAG_LAYOUT_IN_SCREEN or
                WindowManager.LayoutParams.FLAG_LAYOUT_NO_LIMITS,
            PixelFormat.TRANSLUCENT,
        ).apply { gravity = Gravity.TOP or Gravity.START }
        runCatching {
            if (attached) windowManager.updateViewLayout(view, layout) else windowManager.addView(view, layout)
            attached = true
        }.onFailure { Log.e("OpenWhisperOverlay", "Unable to show the proofreading overlay", it) }
    }

    fun hide() {
        if (!attached) return
        attached = false
        runCatching { windowManager.removeView(view) }
    }
}
