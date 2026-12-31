package com.openwhisper.android.accessibility

import android.Manifest
import android.accessibilityservice.AccessibilityService
import android.accessibilityservice.InputMethod
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Intent
import android.content.SharedPreferences
import android.content.pm.PackageManager
import android.content.pm.ServiceInfo
import android.content.res.Configuration
import android.graphics.Rect
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.util.Log
import android.util.DisplayMetrics
import android.view.WindowManager
import android.view.accessibility.AccessibilityEvent
import android.view.accessibility.AccessibilityNodeInfo
import android.view.accessibility.AccessibilityWindowInfo
import android.widget.Toast
import androidx.annotation.RequiresApi
import com.openwhisper.android.MainActivity
import com.openwhisper.android.OpenWhisperApplication
import com.openwhisper.android.audio.AndroidAudioRecorder
import com.openwhisper.android.copyTranscript
import com.openwhisper.android.dictation.BufferedDictationBackend
import com.openwhisper.android.dictation.DeterministicDemoBackend
import com.openwhisper.android.dictation.DictationCoordinator
import com.openwhisper.android.dictation.DictationState
import com.openwhisper.android.dp
import com.openwhisper.android.namedExecutor
import com.openwhisper.android.editor.EditorSessionController
import com.openwhisper.android.editor.InputConnectionEditor
import com.openwhisper.android.overlay.OverlayContext
import com.openwhisper.android.overlay.OverlayDecision
import com.openwhisper.android.overlay.OverlayKeyGeometry
import com.openwhisper.android.overlay.OverlayPolicy
import com.openwhisper.android.overlay.ScreenRect
import com.openwhisper.android.proofread.FixWriter
import com.openwhisper.android.proofread.NativeProofreader
import com.openwhisper.android.proofread.ProofreadController
import com.openwhisper.android.settings.SecureApiKeyStore
import com.openwhisper.android.settings.SettingsRepository
import com.openwhisper.android.update.DailyUpdateCheck
import com.openwhisper.android.update.UpdateNotifier
import java.io.File
import java.util.concurrent.Executor

class OpenWhisperAccessibilityService : AccessibilityService() {
    private val handler = Handler(Looper.getMainLooper())
    private val backgroundExecutor = namedExecutor("openwhisper-dictation")
    private lateinit var settings: SettingsRepository
    private lateinit var focusedFields: FocusedFieldLookup<AccessibilityNodeInfo>
    // The input method exists only on Android 13 and newer; below that this finds nothing.
    private var inputConnectionEditor: () -> InputConnectionEditor? = { null }
    private lateinit var coordinator: DictationCoordinator
    private lateinit var overlay: DictationOverlayWindow
    private var refreshQueued = false
    private val proofreadExecutor = namedExecutor("openwhisper-proofread")
    private lateinit var editors: AccessibilityEditorProvider
    private lateinit var proofreading: ProofreadController
    private lateinit var fixesOverlay: ProofreadOverlay
    private var waitingCheck: Runnable? = null
    private val settingsListener =
        SharedPreferences.OnSharedPreferenceChangeListener { _, _ -> listenForTypingIfProofreading() }

    override fun onServiceConnected() {
        super.onServiceConnected()
        settings = SettingsRepository(this)
        editors = AccessibilityEditorProvider(
            windowRoots = {
                windows
                    .asSequence()
                    .filter { it.type != AccessibilityWindowInfo.TYPE_INPUT_METHOD }
                    .mapNotNull(AccessibilityWindowInfo::getRoot)
            },
        )
        focusedFields = FocusedFieldLookup(
            focusedNode = ::inputFocus,
            focusKey = ::focusKey,
            editorFor = editors::focusedEditor,
            inputConnectionEditor = { inputConnectionEditor() },
        )
        val editorController = EditorSessionController(
            accessibility = { editors.focusedEditor(inputFocus()) },
            inputConnection = { inputConnectionEditor() },
        )
        val recordingStore = OpenWhisperApplication.recordings(this)
        val microphone = AndroidAudioRecorder(this, recordingStore, onNotice = { message ->
            if (coordinator.currentState is DictationState.Listening) {
                Toast.makeText(this, message, Toast.LENGTH_LONG).show()
            }
        }) { level ->
            // Deliver live mic levels to the overlay's equalizer on the UI thread.
            handler.post { if (::overlay.isInitialized) overlay.onAmplitude(level) }
        }
        val liveBackend = BufferedDictationBackend(
            // If Android refuses the microphone foreground service, the microphone never opens.
            recorder = { startMicrophoneForeground(); microphone.start() },
            transcriptions = OpenWhisperApplication.transcriptions(this),
            background = backgroundExecutor,
            // Posted on the service's handler, whose queue onDestroy clears.
            callbacks = Executor { handler.post(it) },
        )
        val demoBackend = DeterministicDemoBackend(handler)
        overlay = DictationOverlayWindow(
            context = this,
            windowManager = getSystemService(WindowManager::class.java),
        ) {
            val failure = coordinator.currentState as? DictationState.Failed
            if (failure == null) {
                coordinator.onMicPressed()
            } else {
                openDictationRecovery(failure.message)
                // With the keyboard closed, opening recovery acknowledges the failure.
                if (overlay.isFloating) coordinator.cancel()
            }
        }
        coordinator = DictationCoordinator(
            selectBackend = { if (settings.demoMode) demoBackend else liveBackend },
            editor = editorController,
            render = ::render,
            onTranscriptReady = ::copyTranscriptToClipboard,
            onNotInserted = { Toast.makeText(this, it, Toast.LENGTH_LONG).show() },
        )
        startProofreading()
        createNotificationChannel()
        updateCheck.run()
        scheduleRefresh(100)
    }

    override fun onAccessibilityEvent(event: AccessibilityEvent?) {
        if (event?.eventType == AccessibilityEvent.TYPE_VIEW_TEXT_CHANGED) return onTyped(event)
        // Each focus or window change may have moved focus to another field.
        if (::focusedFields.isInitialized) focusedFields.forget()
        scheduleRefresh(80)
    }

    /** Heard only while proofreading is on. */
    private fun onTyped(event: AccessibilityEvent) {
        if (!::proofreading.isInitialized || event.isPassword) return
        proofreading.onTyped(event.packageName?.toString().orEmpty())
    }

    @RequiresApi(Build.VERSION_CODES.TIRAMISU)
    override fun onCreateInputMethod(): InputMethod =
        OpenWhisperInputMethod(this) { inputChanged ->
            if (inputChanged && ::focusedFields.isInitialized) focusedFields.forget()
            scheduleRefresh(0)
        }.also { inputConnectionEditor = it::currentEditor }

    /** Redraws in the new light or dark colours. */
    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        if (!::fixesOverlay.isInitialized) return
        overlay.render(coordinator.currentState)
        fixesOverlay.show(proofreading.fixes)
    }

    override fun onInterrupt() {
        if (::coordinator.isInitialized) coordinator.cancel()
        if (::overlay.isInitialized) overlay.hide()
    }

    override fun onDestroy() {
        handler.removeCallbacksAndMessages(null)
        if (::coordinator.isInitialized) coordinator.cancel()
        if (::overlay.isInitialized) overlay.hide()
        if (::fixesOverlay.isInitialized) fixesOverlay.hide()
        if (::settings.isInitialized) settings.removeOnChange(settingsListener)
        backgroundExecutor.shutdownNow()
        proofreadExecutor.shutdownNow()
        stopForeground(STOP_FOREGROUND_REMOVE)
        super.onDestroy()
    }

    private fun scheduleRefresh(delayMs: Long) {
        if (refreshQueued || !::overlay.isInitialized) return
        refreshQueued = true
        handler.postDelayed({
            refreshQueued = false
            // The window that blocks touches hides the keyboard from Android's window list.
            if (!fixesOverlay.blocksTouches) refreshOverlay()
        }, delayMs)
    }

    private fun refreshOverlay() {
        val keyboard = windows
            .firstOrNull { it.type == AccessibilityWindowInfo.TYPE_INPUT_METHOD }
            ?.let { window -> Rect().also(window::getBoundsInScreen) }
            ?.takeIf { it.width() > 0 && it.height() > 0 }
        val context = OverlayContext(
            keyboardBounds = keyboard?.toScreenRect(),
            displayBounds = displayBounds().toScreenRect(),
            controlWidthPx = overlay.controlWidthPx,
            controlHeightPx = overlay.controlHeightPx,
            marginPx = dp(OverlayKeyGeometry.GUTTER_MARGIN_DP).coerceAtLeast(1),
            dictationActive = coordinator.currentState.let {
                it is DictationState.Listening ||
                    it is DictationState.Finalizing ||
                    // A failure while floating stays until the user opens recovery.
                    (it is DictationState.Failed && overlay.isFloating)
            },
        )
        // The policy looks for the focused field only while a keyboard is open, so
        // browsing without one never walks the other app's accessibility tree.
        val decision = OverlayPolicy().decide(context, focusedFields::focusedField)
        when (decision) {
            OverlayDecision.Hidden -> {
                if (coordinator.currentState !is DictationState.Idle) coordinator.cancel()
                overlay.hide()
            }
            is OverlayDecision.Show -> {
                if (!overlay.show(decision.topLeft, context.movementBounds)) scheduleRefresh(250)
            }
            OverlayDecision.Float -> {
                if (!overlay.showFloating(context.movementBounds)) scheduleRefresh(250)
            }
        }
        proofreading.onFieldMayHaveChanged()
        placeFixes(context)
    }

    private fun placeFixes(context: OverlayContext) {
        overlay.leaveRoomForCount(proofreading.fixes.isNotEmpty())
        fixesOverlay.place(
            key = overlay.dockedPosition.takeIf { coordinator.currentState is DictationState.Idle },
            keyWidth = overlay.controlWidthPx,
            keyboardTop = context.keyboardBounds?.top ?: 0,
            displayWidth = context.displayBounds.right,
        )
    }

    private fun startProofreading() {
        val keys = SecureApiKeyStore(this, SecureApiKeyStore.GEMINI)
        val proofreader = lazy { NativeProofreader(File(filesDir, "openproof").path) { keys.load() } }
        val writer = FixWriter(
            field = ::proofreadableField,
            connection = { inputConnectionEditor() },
            afterDelay = { delayMs, task -> handler.postDelayed(task, delayMs) },
            blockTyping = { blocked ->
                fixesOverlay.blockTouches(blocked)
                scheduleRefresh(0)
            },
            onUnplaced = { reportProofreading("A fix could not be placed", getString(com.openwhisper.android.R.string.fix_not_placed)) },
        )
        proofreading = ProofreadController(
            field = ::proofreadableField,
            proofreader = { proofreader.value },
            background = proofreadExecutor,
            callbacks = Executor { handler.post(it) },
            afterPause = { delayMs, task ->
                waitingCheck?.let(handler::removeCallbacks)
                waitingCheck = Runnable(task).also { handler.postDelayed(it, delayMs) }
            },
            write = writer::write,
            show = { fixesOverlay.show(it); scheduleRefresh(0) },
            onError = { reportProofreading("The check failed: $it", getString(com.openwhisper.android.R.string.proofreading_failed, it)) },
        )
        fixesOverlay = ProofreadOverlay(
            context = this,
            windowManager = getSystemService(WindowManager::class.java),
            onAccept = proofreading::accept,
            onIgnore = proofreading::ignore,
            fieldTop = { inputFocus()?.let { node -> Rect().also(node::getBoundsInScreen).top } },
        )
        settings.onChange(settingsListener)
        listenForTypingIfProofreading()
    }

    /** The focused field, unless it holds a password. Only the keyboard's connection knows a web page's password once the page shows it. */
    private fun proofreadableField() =
        editors.focusedEditor(inputFocus())?.takeIf { inputConnectionEditor()?.availability?.allowsDictation != false }

    private fun reportProofreading(log: String, message: String) {
        Log.w("OpenWhisperProofread", log)
        Toast.makeText(this, message, Toast.LENGTH_LONG).show()
    }

    /** With proofreading off, Android never tells this service about typing. */
    private fun listenForTypingIfProofreading() {
        val info = serviceInfo ?: return
        val typing = AccessibilityEvent.TYPE_VIEW_TEXT_CHANGED
        val eventTypes = if (settings.proofreading) info.eventTypes or typing else info.eventTypes and typing.inv()
        if (!settings.proofreading) proofreading.stop()
        if (eventTypes == info.eventTypes) return
        info.eventTypes = eventTypes
        serviceInfo = info
    }

    private fun inputFocus(): AccessibilityNodeInfo? =
        findFocus(AccessibilityNodeInfo.FOCUS_INPUT)
            ?: rootInActiveWindow?.findFocus(AccessibilityNodeInfo.FOCUS_INPUT)

    private fun render(state: DictationState) {
        overlay.render(state)
        if (state is DictationState.Idle || state is DictationState.Failed) stopForeground(STOP_FOREGROUND_REMOVE)
        scheduleRefresh(0)
    }

    /** Throws when Android refuses it; the live backend then reports the message. */
    private fun startMicrophoneForeground() {
        // Android 14 and newer refuse a microphone foreground service without the permission.
        if (checkSelfPermission(Manifest.permission.RECORD_AUDIO) != PackageManager.PERMISSION_GRANTED) {
            throw SecurityException("Microphone permission is required")
        }
        val launch = PendingIntent.getActivity(
            this,
            0,
            Intent(this, MainActivity::class.java),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
        val notification = android.app.Notification.Builder(this, NOTIFICATION_CHANNEL)
            .setSmallIcon(android.R.drawable.ic_btn_speak_now)
            .setContentTitle(getString(com.openwhisper.android.R.string.listening_notification_title))
            .setContentText(getString(com.openwhisper.android.R.string.listening_notification_text))
            .setContentIntent(launch)
            .setOngoing(true)
            .build()
        try {
            if (Build.VERSION.SDK_INT >= 30) {
                startForeground(NOTIFICATION_ID, notification, ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE)
            } else {
                startForeground(NOTIFICATION_ID, notification)
            }
        } catch (error: RuntimeException) {
            Log.e("OpenWhisperService", "Unable to start the microphone foreground service", error)
            throw IllegalStateException("Unable to start microphone", error)
        }
    }

    private fun copyTranscriptToClipboard(transcript: String): Boolean =
        runCatching { copyTranscript(transcript) }
            .onFailure { error -> Log.e("OpenWhisperService", "Unable to copy completed transcript", error) }
            .isSuccess

    private fun openDictationRecovery(message: String) {
        startActivity(
            Intent(this, MainActivity::class.java).apply {
                addFlags(
                    Intent.FLAG_ACTIVITY_NEW_TASK or
                        Intent.FLAG_ACTIVITY_CLEAR_TOP or
                        Intent.FLAG_ACTIVITY_SINGLE_TOP,
                )
                putExtra(MainActivity.EXTRA_DICTATION_ERROR, message)
            },
        )
    }

    private fun createNotificationChannel() {
        val manager = getSystemService(NotificationManager::class.java)
        manager.createNotificationChannel(
            NotificationChannel(
                NOTIFICATION_CHANNEL,
                getString(com.openwhisper.android.R.string.notification_channel_name),
                NotificationManager.IMPORTANCE_LOW,
            ),
        )
    }

    private fun Rect.toScreenRect() = ScreenRect(left, top, right, bottom)

    private val updateCheck = object : Runnable {
        override fun run() {
            UpdateNotifier.checkIfDue(this@OpenWhisperAccessibilityService)
            handler.postDelayed(this, DailyUpdateCheck.CHECK_INTERVAL_MS)
        }
    }

    @Suppress("DEPRECATION")
    private fun displayBounds(): Rect {
        if (Build.VERSION.SDK_INT >= 30) {
            return getSystemService(WindowManager::class.java).maximumWindowMetrics.bounds
        }
        val metrics = DisplayMetrics()
        getSystemService(WindowManager::class.java).defaultDisplay.getRealMetrics(metrics)
        return Rect(0, 0, metrics.widthPixels, metrics.heightPixels)
    }

    private companion object {
        const val NOTIFICATION_CHANNEL = "openwhisper_dictation"
        const val NOTIFICATION_ID = 7001
    }
}
