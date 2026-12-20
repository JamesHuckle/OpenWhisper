package com.openwhisper.android.accessibility

import android.Manifest
import android.accessibilityservice.AccessibilityService
import android.accessibilityservice.InputMethod
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Intent
import android.content.pm.PackageManager
import android.content.pm.ServiceInfo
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
import com.openwhisper.android.settings.SettingsRepository
import com.openwhisper.android.update.DailyUpdateCheck
import com.openwhisper.android.update.UpdateNotifier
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

    override fun onServiceConnected() {
        super.onServiceConnected()
        settings = SettingsRepository(this)
        val editorProvider = AccessibilityEditorProvider(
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
            editorFor = editorProvider::focusedEditor,
            inputConnectionEditor = { inputConnectionEditor() },
        )
        val editorController = EditorSessionController(
            accessibility = { editorProvider.focusedEditor(inputFocus()) },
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
        createNotificationChannel()
        UpdateNotifier.checkIfDue(this)
        handler.postDelayed(updateCheck, DailyUpdateCheck.CHECK_INTERVAL_MS)
        scheduleRefresh(100)
    }

    override fun onAccessibilityEvent(event: AccessibilityEvent?) {
        // The service listens only for focus and window changes (not typing), and
        // each one may have moved focus to another field.
        if (::focusedFields.isInitialized) focusedFields.forget()
        scheduleRefresh(80)
    }

    @RequiresApi(Build.VERSION_CODES.TIRAMISU)
    override fun onCreateInputMethod(): InputMethod =
        OpenWhisperInputMethod(this) { inputChanged ->
            if (inputChanged && ::focusedFields.isInitialized) focusedFields.forget()
            scheduleRefresh(0)
        }.also { inputConnectionEditor = it::currentEditor }

    override fun onInterrupt() {
        if (::coordinator.isInitialized) coordinator.cancel()
        if (::overlay.isInitialized) overlay.hide()
    }

    override fun onDestroy() {
        handler.removeCallbacksAndMessages(null)
        if (::coordinator.isInitialized) coordinator.cancel()
        if (::overlay.isInitialized) overlay.hide()
        backgroundExecutor.shutdownNow()
        stopForeground(STOP_FOREGROUND_REMOVE)
        super.onDestroy()
    }

    private fun scheduleRefresh(delayMs: Long) {
        if (refreshQueued || !::overlay.isInitialized) return
        refreshQueued = true
        handler.postDelayed({
            refreshQueued = false
            refreshOverlay()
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

    private fun copyTranscriptToClipboard(transcript: String): Boolean {
        val copied = runCatching { copyTranscript(transcript) }
            .onFailure { error -> Log.e("OpenWhisperService", "Unable to copy completed transcript", error) }
            .isSuccess
        // Android 13 and newer confirm every copy themselves.
        if (copied && Build.VERSION.SDK_INT <= Build.VERSION_CODES.S_V2) {
            Toast.makeText(
                this,
                com.openwhisper.android.R.string.transcript_copied,
                Toast.LENGTH_SHORT,
            ).show()
        }
        return copied
    }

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
