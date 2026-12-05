package com.openwhisper.android.accessibility

import android.os.SystemClock
import android.view.MotionEvent
import android.view.View
import android.view.WindowManager
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import com.openwhisper.android.overlay.OverlayMovementBounds
import com.openwhisper.android.overlay.ScreenPoint
import java.lang.reflect.Proxy
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test
import org.junit.runner.RunWith

/** Which layouts the dictation microphone sends to WindowManager, and when it skips one. */
@RunWith(AndroidJUnit4::class)
class DictationOverlayWindowTest {
    private val instrumentation = InstrumentationRegistry.getInstrumentation()
    private val context = instrumentation.targetContext
    private val bounds = OverlayMovementBounds(minX = 0, maxX = 1000, minY = 0, maxY = 2000)
    private val windowCalls = mutableListOf<String>()
    private var failNextUpdate = false
    private lateinit var microphone: View

    /** Records each call as "method x,y" and hands back the added view for touches. */
    private val windowManager = Proxy.newProxyInstance(
        WindowManager::class.java.classLoader,
        arrayOf(WindowManager::class.java),
    ) { _, method, arguments ->
        val layout = arguments?.getOrNull(1) as? WindowManager.LayoutParams
        windowCalls += listOfNotNull(method.name, layout?.let { "${it.x},${it.y}" }).joinToString(" ")
        if (method.name == "addView") microphone = arguments!![0] as View
        if (method.name == "updateViewLayout" && failNextUpdate) {
            failNextUpdate = false
            throw IllegalStateException("window gone")
        }
        null
    } as WindowManager

    private lateinit var overlay: DictationOverlayWindow

    @Before
    fun createOverlayWithoutSavedPosition() {
        context.getSharedPreferences("openwhisper_overlay_position", 0).edit().clear().commit()
        instrumentation.runOnMainSync { overlay = DictationOverlayWindow(context, windowManager) {} }
    }

    @Test
    fun repeatedRefreshAtTheSamePlaceSkipsWindowManager() {
        val shown = onMain { (1..3).map { overlay.show(ScreenPoint(100, 200), bounds) } }
        assertEquals(listOf(true, true, true), shown)
        assertEquals(listOf("addView 100,200"), windowCalls)
    }

    @Test
    fun movedPositionOrChangedBoundsStillMoveTheMicrophone() {
        onMain {
            overlay.show(ScreenPoint(100, 200), bounds)
            overlay.show(ScreenPoint(150, 200), bounds)
            // A rotated or resized display keeps the same corner but must still relayout.
            overlay.show(ScreenPoint(150, 200), bounds.copy(maxX = 800))
        }
        assertEquals(
            listOf("addView 100,200", "updateViewLayout 150,200", "updateViewLayout 150,200"),
            windowCalls,
        )
    }

    @Test
    fun failedLayoutAndHideForgetTheLastPlace() {
        val shown = onMain {
            overlay.show(ScreenPoint(100, 200), bounds)
            overlay.show(ScreenPoint(150, 200), bounds)
            failNextUpdate = true
            val failed = overlay.show(ScreenPoint(100, 200), bounds)
            // The failure detached the microphone, so the next refresh adds it again.
            val readded = overlay.show(ScreenPoint(100, 200), bounds)
            overlay.hide()
            listOf(failed, readded, overlay.show(ScreenPoint(100, 200), bounds))
        }
        assertEquals(listOf(false, true, true), shown)
        assertEquals(
            listOf(
                "addView 100,200",
                "updateViewLayout 150,200",
                "updateViewLayout 100,200",
                "addView 100,200",
                "removeView",
                "addView 100,200",
            ),
            windowCalls,
        )
    }

    @Test
    fun dragSendsOnlyNewPositionsAndKeepsWorkingAfterAFailedMove() {
        val downTime = SystemClock.uptimeMillis()
        fun touch(action: Int, y: Int) {
            val event = MotionEvent.obtain(downTime, SystemClock.uptimeMillis(), action, 0f, y.toFloat(), 0)
            microphone.dispatchTouchEvent(event)
            event.recycle()
        }
        val refloated = onMain {
            // Floating with no docked place first starts in the top-left corner, where
            // a plain drag moves the key.
            overlay.showFloating(bounds)
            touch(MotionEvent.ACTION_DOWN, 0)
            touch(MotionEvent.ACTION_MOVE, 300)
            touch(MotionEvent.ACTION_MOVE, 300)
            // Past the bottom edge the clamped position stays the same.
            touch(MotionEvent.ACTION_MOVE, 5000)
            touch(MotionEvent.ACTION_MOVE, 6000)
            failNextUpdate = true
            touch(MotionEvent.ACTION_MOVE, 400)
            touch(MotionEvent.ACTION_UP, 400)
            // The next refresh retries the move that failed.
            overlay.showFloating(bounds)
        }
        assertTrue(refloated)
        assertEquals(
            listOf(
                "addView 0,0",
                "updateViewLayout 0,300",
                "updateViewLayout 0,2000",
                "updateViewLayout 0,400",
                "updateViewLayout 0,400",
            ),
            windowCalls,
        )
    }

    private fun <T> onMain(block: () -> T): T {
        var result: T? = null
        instrumentation.runOnMainSync { result = block() }
        @Suppress("UNCHECKED_CAST")
        return result as T
    }
}
