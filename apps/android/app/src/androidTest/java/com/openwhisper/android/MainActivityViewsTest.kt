package com.openwhisper.android

import android.Manifest
import android.accessibilityservice.AccessibilityServiceInfo
import android.content.ClipboardManager
import android.content.pm.PackageManager
import android.graphics.Color
import android.util.TypedValue
import android.view.Gravity
import android.view.View
import android.view.ViewGroup
import android.view.accessibility.AccessibilityManager
import android.widget.Button
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.Switch
import android.widget.TextView
import androidx.lifecycle.Lifecycle
import androidx.test.core.app.ActivityScenario
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import androidx.test.runner.lifecycle.ActivityLifecycleCallback
import androidx.test.runner.lifecycle.ActivityLifecycleMonitorRegistry
import androidx.test.runner.lifecycle.Stage
import com.openwhisper.android.accessibility.OpenWhisperAccessibilityService
import com.openwhisper.android.recordings.RecordingStore
import com.openwhisper.android.recordings.StoredRecording
import com.openwhisper.android.settings.SecureApiKeyStore
import java.security.Security
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test
import org.junit.runner.RunWith

/** The main screen's labels, buttons and saved-recording rows, as built in code. */
@RunWith(AndroidJUnit4::class)
class MainActivityViewsTest {
    private val context = InstrumentationRegistry.getInstrumentation().targetContext
    private lateinit var recording: StoredRecording

    @Before
    fun saveOneRecording() {
        // Keeps the automatic update check from opening a dialog over the screen.
        context.getSharedPreferences("openwhisper_updates", 0)
            .edit()
            .putLong("last_check_epoch_ms", System.currentTimeMillis())
            .commit()
        // With no key saved, a retry fails without any request.
        SecureApiKeyStore(context).clear()
        recording = import("pin-test.wav")
    }

    @After
    fun deleteRecording() = delete(recording)

    private fun import(name: String, bytes: Int = 10): StoredRecording = OpenWhisperApplication.recordings(context)
        .import(name, "audio/wav", "wav", ByteArray(bytes).inputStream())

    private fun delete(saved: StoredRecording) {
        OpenWhisperApplication.recordings(context).file(saved).parentFile?.deleteRecursively()
    }

    private fun contentViews(activity: MainActivity): List<View> {
        val scroll = activity.findViewById<ViewGroup>(android.R.id.content).getChildAt(0) as ScrollView
        val content = scroll.getChildAt(0) as LinearLayout
        return (0 until content.childCount).map(content::getChildAt)
    }

    /** The open and transcribe buttons of [name]'s row, or null when it has none. */
    private fun recordingRow(activity: MainActivity, name: String): LinearLayout? {
        val rows = contentViews(activity)[19] as LinearLayout
        return (0 until rows.childCount).map(rows::getChildAt).filterIsInstance<LinearLayout>()
            .singleOrNull { (it.getChildAt(0) as? Button)?.text?.startsWith("$name\n") == true }
    }

    /** The transcript panel directly below [name]'s row, or null when it has none. */
    private fun transcriptPanel(activity: MainActivity, name: String): LinearLayout? {
        val rows = contentViews(activity)[19] as LinearLayout
        val row = recordingRow(activity, name) ?: return null
        val next = rows.getChildAt(rows.indexOfChild(row) + 1) as? LinearLayout ?: return null
        return next.takeIf { it.getChildAt(0) !is Button }
    }

    /** Waits until the screen has shown everything it asked its storage thread for. */
    private fun awaitStorage(scenario: ActivityScenario<MainActivity>) {
        lateinit var activity: MainActivity
        scenario.onActivity { activity = it }
        activity.storageExecutor.submit {}.get(5, TimeUnit.SECONDS)
        InstrumentationRegistry.getInstrumentation().waitForIdleSync()
    }

    /** Runs [check] on a newly opened screen that has shown what it saved. */
    private fun onMainScreen(check: (MainActivity) -> Unit) {
        ActivityScenario.launch(MainActivity::class.java).use { scenario ->
            awaitStorage(scenario)
            scenario.onActivity(check)
        }
    }

    private fun sp(value: Float) =
        TypedValue.applyDimension(TypedValue.COMPLEX_UNIT_SP, value, context.resources.displayMetrics)

    private fun assertLabel(label: View, text: String, size: Float, color: Int) {
        assertFalse(label is Button || label is EditText)
        assertEquals(text, (label as TextView).text.toString())
        assertEquals(size, label.textSize, 0.01f)
        assertEquals(color, label.currentTextColor)
    }

    private fun assertPadding(view: View, topDp: Int, bottomDp: Int) = assertEquals(
        listOf(0, context.dp(topDp), 0, context.dp(bottomDp)),
        listOf(view.paddingLeft, view.paddingTop, view.paddingRight, view.paddingBottom),
    )

    private fun assertButton(button: View, textRes: Int) {
        assertEquals(context.getString(textRes), (button as Button).text.toString())
        assertFalse(button.isAllCaps)
    }

    @Test
    fun mainScreenKeepsItsLabels() = onMainScreen { activity ->
        val views = contentViews(activity)
        val defaultSize = TextView(activity).textSize
        assertLabel(views[0], context.getString(R.string.app_name), sp(30f), Color.rgb(24, 24, 32))
        assertPadding(views[0], 0, 0)
        assertLabel(views[1], context.getString(R.string.main_tagline), sp(16f), SECONDARY)
        assertPadding(views[1], 8, 24)
        assertLabel(views[10], context.getString(R.string.demo_mode_explanation), defaultSize, SECONDARY)
        assertPadding(views[10], 0, 0)
        assertLabel(views[16], context.getString(R.string.audio_and_recovery), sp(19f), HEADING)
        assertPadding(views[16], 26, 8)
        assertLabel(views[18], "", defaultSize, SECONDARY)
        assertPadding(views[18], 7, 7)
    }

    @Test
    fun mainScreenKeepsItsStatusRows() = onMainScreen { activity ->
        val views = contentViews(activity)
        val accessibilityEnabled = activity.getSystemService(AccessibilityManager::class.java)
            .getEnabledAccessibilityServiceList(AccessibilityServiceInfo.FEEDBACK_ALL_MASK)
            .any { it.resolveInfo.serviceInfo.name == OpenWhisperAccessibilityService::class.java.name }
        val accessibility = if (accessibilityEnabled) R.string.enabled else R.string.not_enabled
        assertLabel(views[2], status(R.string.accessibility_service_label, accessibility), sp(17f), HEADING)
        assertPadding(views[2], 0, 8)
        val microphoneGranted =
            activity.checkSelfPermission(Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED
        val microphone = if (microphoneGranted) R.string.granted else R.string.not_granted
        assertLabel(views[4], status(R.string.microphone_permission_label, microphone), sp(17f), HEADING)
        assertPadding(views[4], 22, 8)
        assertLabel(views[6], status(R.string.api_key_label, R.string.not_saved), sp(17f), HEADING)
        assertPadding(views[6], 22, 8)
    }

    @Test
    fun mainScreenKeepsItsButtons() = onMainScreen { activity ->
        val views = contentViews(activity)
        assertEquals(20, views.size)
        assertButton(views[3], R.string.enable_accessibility)
        assertButton(views[5], R.string.grant_microphone)
        assertTrue(views[7] is EditText)
        val keyButtons = views[8] as LinearLayout
        assertEquals(Gravity.END, keyButtons.gravity and Gravity.RELATIVE_HORIZONTAL_GRAVITY_MASK)
        assertButton(clearButton(activity), R.string.clear)
        assertButton(saveButton(activity), R.string.save_securely)
        assertEquals(context.getString(R.string.demo_mode), (views[9] as Switch).text.toString())
        val proofreading = views[11] as Switch
        assertEquals(context.getString(R.string.proofreading), proofreading.text.toString())
        assertFalse("it sends what is typed, so it starts off", proofreading.isChecked)
        assertEquals(View.GONE, views[13].visibility)
        proofreading.isChecked = true
        assertEquals("its key shows only while it is on", View.VISIBLE, views[13].visibility)
        proofreading.isChecked = false
        assertButton(views[14], R.string.open_demo)
        assertPadding(views[14], 20, 0)
        assertButton(views[15], R.string.check_for_updates)
        assertButton(views[17], R.string.transcribe_audio_file)
    }

    @Test
    fun aSavedRecordingRowOpensAndTranscribesIt() = onMainScreen { activity ->
        val row = requireNotNull(recordingRow(activity, "pin-test.wav"))
        val openButton = row.getChildAt(0) as Button
        assertEquals(rowText(activity, recording, "1 KB"), openButton.text.toString())
        assertFalse(openButton.isAllCaps)
        assertEquals(Gravity.START or Gravity.CENTER_VERTICAL, openButton.gravity)
        assertEquals(context.getString(R.string.open_raw_recording, "pin-test.wav"), openButton.contentDescription)
        val transcribeButton = row.getChildAt(1)
        assertButton(transcribeButton, R.string.quick_transcribe)
        assertEquals(context.getString(R.string.retranscribe_recording, "pin-test.wav"), transcribeButton.contentDescription)
        assertTrue(transcribeButton.isEnabled)
    }

    @Test
    fun everyRecordingKeptIsShownWithItsTranscript() {
        val names = (2..RecordingStore.RETAIN_COUNT).map { "kept-$it.wav" }
        val saved = names.map { name ->
            import(name).also { OpenWhisperApplication.recordings(context).finish(it.id, "complete", transcript = name) }
        }
        try {
            onMainScreen { activity ->
                names.forEach { name ->
                    val panel = requireNotNull(transcriptPanel(activity, name))
                    assertEquals(name, (panel.getChildAt(0) as TextView).text.toString())
                }
            }
        } finally {
            saved.forEach(::delete)
        }
    }

    private fun rowText(activity: MainActivity, saved: StoredRecording, size: String) = context.getString(
        R.string.saved_recording_format, saved.name, activity.formatRecordingTime(saved.createdAtMs), size, "saved",
    )

    @Test
    fun recordingSizesRoundToTheNearestUnit() {
        val sizes = mapOf(import("small.wav", 1_536) to "2 KB", import("large.wav", 1_048_100) to "1.0 MB")
        try {
            onMainScreen { activity ->
                sizes.forEach { (saved, size) ->
                    val row = requireNotNull(recordingRow(activity, saved.name))
                    assertEquals(rowText(activity, saved, size), (row.getChildAt(0) as Button).text.toString())
                }
            }
        } finally {
            sizes.keys.forEach(::delete)
        }
    }

    @Test
    fun completedRecordingShowsTranscriptWithCopyAndShowMoreToggle() {
        val longText = (1..20).joinToString("\n") { "Line $it of the saved transcript from OpenWhisper." }
        OpenWhisperApplication.recordings(context).finish(recording.id, "complete", transcript = longText)
        onMainScreen { activity ->
            val panel = requireNotNull(transcriptPanel(activity, "pin-test.wav"))
            val text = panel.getChildAt(0) as TextView
            val actions = panel.getChildAt(1) as LinearLayout
            val toggle = actions.getChildAt(0) as Button
            val copy = actions.getChildAt(2) as Button

            assertEquals(longText, text.text.toString())
            assertEquals(3, text.maxLines)
            assertEquals(View.VISIBLE, toggle.visibility)
            assertEquals(activity.getString(R.string.show_more), toggle.text.toString())
            assertEquals(activity.getString(R.string.copy_transcript), copy.text.toString())
            assertEquals(activity.getString(R.string.copy_transcript_for, "pin-test.wav"), copy.contentDescription)

            copy.performClick()
            val clip = activity.getSystemService(ClipboardManager::class.java).primaryClip
            assertEquals(longText, clip?.getItemAt(0)?.text?.toString())

            toggle.performClick()
            assertEquals(Int.MAX_VALUE, text.maxLines)
            assertEquals(activity.getString(R.string.show_less), toggle.text.toString())
            toggle.performClick()
            assertEquals(3, text.maxLines)
            assertEquals(activity.getString(R.string.show_more), toggle.text.toString())
        }
    }

    private fun transcriptText(activity: MainActivity) =
        requireNotNull(transcriptPanel(activity, "pin-test.wav")).getChildAt(0) as TextView

    private fun transcriptToggle(activity: MainActivity) =
        (requireNotNull(transcriptPanel(activity, "pin-test.wav")).getChildAt(1) as LinearLayout).getChildAt(0) as Button

    @Test
    fun anExpandedTranscriptStaysExpandedUntilItIsShort() {
        val store = OpenWhisperApplication.recordings(context)
        store.finish(recording.id, "complete", transcript = "Line\n".repeat(20))
        ActivityScenario.launch(MainActivity::class.java).use { scenario ->
            awaitStorage(scenario)
            scenario.onActivity { transcriptToggle(it).performClick() }
            listOf({ refresh(scenario) }, { scenario.recreate() }).forEach { rebuild ->
                rebuild()
                awaitStorage(scenario)
                scenario.onActivity { activity ->
                    assertEquals(Int.MAX_VALUE, transcriptText(activity).maxLines)
                    assertEquals(activity.getString(R.string.show_less), transcriptToggle(activity).text.toString())
                    assertEquals(View.VISIBLE, transcriptToggle(activity).visibility)
                }
            }

            store.finish(recording.id, "complete", transcript = "Hello phone")
            refresh(scenario)
            awaitStorage(scenario)
            scenario.onActivity { activity ->
                assertEquals(3, transcriptText(activity).maxLines)
                assertEquals(View.GONE, transcriptToggle(activity).visibility)
            }
        }
    }

    @Test
    fun showMoreFollowsTheTranscriptsWidth() {
        OpenWhisperApplication.recordings(context).finish(recording.id, "complete", transcript = "Hello phone ".repeat(4))
        ActivityScenario.launch(MainActivity::class.java).use { scenario ->
            awaitStorage(scenario)
            listOf(60 to View.VISIBLE, 2_000 to View.GONE).forEach { (widthDp, visibility) ->
                scenario.onActivity { activity ->
                    val panel = requireNotNull(transcriptPanel(activity, "pin-test.wav"))
                    panel.layoutParams = panel.layoutParams.apply { width = activity.dp(widthDp) }
                }
                awaitStorage(scenario)
                scenario.onActivity { assertEquals(visibility, transcriptToggle(it).visibility) }
            }
        }
    }

    /** Resumes the screen again, which lists the recordings afresh. */
    private fun refresh(scenario: ActivityScenario<MainActivity>) {
        scenario.moveToState(Lifecycle.State.STARTED)
        scenario.moveToState(Lifecycle.State.RESUMED)
    }

    @Test
    fun shortTranscriptHidesShowMoreAndBlankTranscriptHidesPanel() {
        val short = import("short.wav")
        val store = OpenWhisperApplication.recordings(context)
        store.finish(short.id, "complete", transcript = "Hello phone")
        store.finish(recording.id, "complete", transcript = " \n ")
        try {
            onMainScreen { activity ->
                val panel = requireNotNull(transcriptPanel(activity, "short.wav"))
                val actions = panel.getChildAt(1) as LinearLayout
                assertEquals("Hello phone", (panel.getChildAt(0) as TextView).text.toString())
                assertEquals(View.GONE, actions.getChildAt(0).visibility)
                assertEquals(View.VISIBLE, actions.getChildAt(2).visibility)
                assertNull(transcriptPanel(activity, "pin-test.wav"))
            }
        } finally {
            delete(short)
        }
    }

    @Test
    fun resumeAndRetryNeverWaitForStorageOnTheMainThread() {
        val store = OpenWhisperApplication.recordings(context)
        val transcriptions = OpenWhisperApplication.transcriptions(context)
        ActivityScenario.launch(MainActivity::class.java).use { scenario ->
            awaitStorage(scenario)
            val storageReady = CountDownLatch(1)
            scenario.onActivity { activity ->
                activity.storageExecutor.execute { storageReady.await(30, TimeUnit.SECONDS) }
                (contentViews(activity)[6] as TextView).text = ""
            }
            val newer = import("newer.wav")
            try {
                refresh(scenario)
                scenario.onActivity { activity ->
                    val row = requireNotNull(recordingRow(activity, "pin-test.wav"))
                    (row.getChildAt(1) as Button).performClick()
                }

                // Storage is stuck: the screen is usable and shows what it had.
                InstrumentationRegistry.getInstrumentation().waitForIdleSync()
                scenario.onActivity { activity ->
                    assertEquals("", (contentViews(activity)[6] as TextView).text.toString())
                    assertNotNull(recordingRow(activity, "pin-test.wav"))
                    assertNull(recordingRow(activity, "newer.wav"))
                }
                assertEquals("saved", store.get(recording.id)?.status)
                assertTrue(transcriptions.runningIds().isEmpty())

                storageReady.countDown()
                awaitStorage(scenario)
                scenario.onActivity { activity ->
                    assertEquals(
                        status(R.string.api_key_label, R.string.not_saved),
                        (contentViews(activity)[6] as TextView).text.toString(),
                    )
                    assertNotNull(recordingRow(activity, "newer.wav"))
                }
                assertRetryFailsWithoutAKey()
            } finally {
                storageReady.countDown()
                delete(newer)
            }
        }
    }

    @Test
    fun aRetryTappedJustBeforeTheScreenClosesIsStillSubmitted() {
        val store = OpenWhisperApplication.recordings(context)
        val storageReady = CountDownLatch(1)
        lateinit var closed: MainActivity
        ActivityScenario.launch(MainActivity::class.java).use { scenario ->
            awaitStorage(scenario)
            scenario.onActivity { activity ->
                closed = activity
                activity.storageExecutor.execute { storageReady.await(30, TimeUnit.SECONDS) }
                val row = requireNotNull(recordingRow(activity, "pin-test.wav"))
                (row.getChildAt(1) as Button).performClick()
            }
        }
        assertEquals("saved", store.get(recording.id)?.status)

        storageReady.countDown()
        assertTrue(closed.storageExecutor.awaitTermination(5, TimeUnit.SECONDS))
        assertRetryFailsWithoutAKey()
    }

    @Test
    fun aRetryOfARecordingCleanupDeletedDropsItsRow() {
        ActivityScenario.launch(MainActivity::class.java).use { scenario ->
            awaitStorage(scenario)
            delete(recording)
            scenario.onActivity { activity ->
                val row = requireNotNull(recordingRow(activity, "pin-test.wav"))
                (row.getChildAt(1) as Button).performClick()
            }
            awaitStorage(scenario)
            awaitStorage(scenario)
            scenario.onActivity { activity -> assertNull(recordingRow(activity, "pin-test.wav")) }
        }
    }

    @Test
    fun aSavedKeyShowsInItsFieldAndStatus() {
        SecureApiKeyStore(context).save(SAVED_KEY)
        onMainScreen { assertKeyShown(it, SAVED_KEY, R.string.saved_securely) }
    }

    @Test
    fun aKeyThatCannotBeReadIsKeptByABlankSaveAndRemovedByClear() {
        val store = SecureApiKeyStore(context)
        store.save(SAVED_KEY)
        withoutKeystore {
            ActivityScenario.launch(MainActivity::class.java).use { scenario ->
                awaitStorage(scenario)
                scenario.onActivity { activity ->
                    assertKeyShown(activity, "", R.string.saved_but_unreadable)
                    saveButton(activity).performClick()
                }
                awaitStorage(scenario)
                scenario.onActivity { assertKeyShown(it, "", R.string.saved_but_unreadable) }
            }
        }
        assertEquals(SAVED_KEY, store.load())

        withoutKeystore {
            ActivityScenario.launch(MainActivity::class.java).use { scenario ->
                awaitStorage(scenario)
                scenario.onActivity { clearButton(it).performClick() }
                awaitStorage(scenario)
                scenario.onActivity { assertKeyShown(it, "", R.string.not_saved) }
            }
        }
        assertNull(store.load())
    }

    @Test
    fun aKeyThatCannotBeReadFillsItsFieldOnceItCan() {
        SecureApiKeyStore(context).save(SAVED_KEY)
        lateinit var scenario: ActivityScenario<MainActivity>
        withoutKeystore {
            scenario = ActivityScenario.launch(MainActivity::class.java)
            awaitStorage(scenario)
        }
        scenario.use {
            refresh(scenario)
            awaitStorage(scenario)
            scenario.onActivity { assertKeyShown(it, SAVED_KEY, R.string.saved_securely) }
        }
    }

    @Test
    fun aBlankSaveBeforeTheSavedKeyShowsKeepsIt() =
        assertKeyAfterActingBeforeItShows(shown = SAVED_KEY, saved = SAVED_KEY) { saveButton(it).performClick() }

    @Test
    fun clearBeforeTheSavedKeyShowsRemovesIt() =
        assertKeyAfterActingBeforeItShows(shown = "", saved = null) { clearButton(it).performClick() }

    @Test
    fun aNewKeySavedBeforeTheSavedKeyShowsReplacesIt() =
        assertKeyAfterActingBeforeItShows(shown = "sk-new", saved = "sk-new") {
            keyField(it).setText("sk-new")
            saveButton(it).performClick()
        }

    @Test
    fun aKeyBeingEnteredBeforeTheSavedKeyShowsIsLeftAlone() {
        assertKeyAfterActingBeforeItShows(shown = "sk-n", saved = SAVED_KEY) { keyField(it).setText("sk-n") }
        // Tapped but still empty: a paste must not join the saved key.
        assertKeyAfterActingBeforeItShows(shown = "", saved = SAVED_KEY) {
            assertTrue(keyField(it).requestFocusFromTouch())
        }
    }

    /** Runs [act] once the saved key has been read but is not yet on the screen. */
    private fun assertKeyAfterActingBeforeItShows(shown: String, saved: String?, act: (MainActivity) -> Unit) {
        val store = SecureApiKeyStore(context)
        store.save(SAVED_KEY)
        val storageReady = CountDownLatch(1)
        val holdStorage = ActivityLifecycleCallback { activity, stage ->
            if (activity is MainActivity && stage == Stage.PRE_ON_CREATE) {
                activity.storageExecutor.execute { storageReady.await(30, TimeUnit.SECONDS) }
            }
        }
        val lifecycle = ActivityLifecycleMonitorRegistry.getInstance()
        lifecycle.addLifecycleCallback(holdStorage)
        try {
            ActivityScenario.launch(MainActivity::class.java).use { scenario ->
                scenario.onActivity { activity ->
                    // The main thread never reads the key itself.
                    assertEquals("", keyField(activity).text.toString())
                    storageReady.countDown()
                    activity.storageExecutor.submit {}.get(5, TimeUnit.SECONDS)
                    act(activity)
                }
                awaitStorage(scenario)
                scenario.onActivity { activity ->
                    val state = if (saved == null) R.string.not_saved else R.string.saved_securely
                    assertKeyShown(activity, shown, state)
                }
            }
        } finally {
            storageReady.countDown()
            lifecycle.removeLifecycleCallback(holdStorage)
        }
        assertEquals(saved, store.load())
    }

    private fun keyField(activity: MainActivity) = contentViews(activity)[7] as EditText

    private fun clearButton(activity: MainActivity) = (contentViews(activity)[8] as LinearLayout).getChildAt(0)

    private fun saveButton(activity: MainActivity) = (contentViews(activity)[8] as LinearLayout).getChildAt(1)

    private fun assertKeyShown(activity: MainActivity, text: String, stateRes: Int) {
        assertEquals(text, keyField(activity).text.toString())
        assertEquals(status(R.string.api_key_label, stateRes), (contentViews(activity)[6] as TextView).text.toString())
    }

    /** Runs [block] while every Keystore call fails, as when its service is down. */
    private fun withoutKeystore(block: () -> Unit) {
        val position = Security.getProviders().indexOfFirst { it.name == "AndroidKeyStore" } + 1
        val keystore = Security.getProvider("AndroidKeyStore")
        Security.removeProvider(keystore.name)
        try {
            block()
        } finally {
            Security.insertProviderAt(keystore, position)
        }
    }

    private fun assertRetryFailsWithoutAKey() {
        val transcriptions = OpenWhisperApplication.transcriptions(context)
        val deadline = System.currentTimeMillis() + 5_000
        while (recording.id in transcriptions.runningIds() && System.currentTimeMillis() < deadline) {
            Thread.sleep(10)
        }
        assertEquals("failed", OpenWhisperApplication.recordings(context).get(recording.id)?.status)
    }

    private fun status(label: Int, state: Int) = context.getString(
        R.string.status_format,
        context.getString(label),
        context.getString(state),
    )

    private companion object {
        const val SAVED_KEY = "sk-saved"
        val HEADING = Color.rgb(35, 35, 45)
        val SECONDARY = Color.rgb(82, 82, 96)
    }
}
