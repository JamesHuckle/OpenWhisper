package com.openwhisper.android

import android.Manifest
import android.accessibilityservice.AccessibilityServiceInfo
import android.app.Activity
import android.app.AlertDialog
import android.content.Intent
import android.content.pm.PackageManager
import android.graphics.Color
import android.graphics.drawable.GradientDrawable
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.provider.Settings
import android.provider.OpenableColumns
import android.text.InputType
import android.text.TextUtils
import android.text.format.DateUtils
import android.view.Gravity
import android.view.View
import android.view.accessibility.AccessibilityManager
import android.widget.Button
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.Switch
import android.widget.TextView
import androidx.core.content.FileProvider
import com.openwhisper.android.accessibility.OpenWhisperAccessibilityService
import com.openwhisper.android.demo.DemoTargetActivity
import com.openwhisper.android.recordings.RecordingStore
import com.openwhisper.android.recordings.StoredRecording
import com.openwhisper.android.settings.SecureApiKeyStore
import com.openwhisper.android.settings.SettingsRepository
import com.openwhisper.android.transcription.TranscriptionJob
import com.openwhisper.android.transcription.TranscriptionManager
import com.openwhisper.android.transcription.TranscriptionOrigin
import com.openwhisper.android.update.AndroidUpdateClient
import com.openwhisper.android.update.UpdateManifest
import com.openwhisper.android.update.UpdateNotifier
import java.io.File

class MainActivity : Activity() {
    private lateinit var accessibilityStatus: TextView
    private lateinit var microphoneStatus: TextView
    private lateinit var openAiKey: ApiKeySection
    private lateinit var geminiKey: ApiKeySection
    private lateinit var settingsRepository: SettingsRepository
    private lateinit var recordingStore: RecordingStore
    private lateinit var transcriptions: TranscriptionManager
    private lateinit var recordingsContainer: LinearLayout
    private lateinit var importStatus: TextView
    private val expandedTranscriptIds = mutableSetOf<String>()
    private val updateClient = AndroidUpdateClient()
    private val updateExecutor = namedExecutor("openwhisper-updater")
    private val audioExecutor = namedExecutor("openwhisper-audio-import")
    // Reads and saves app data off the main thread, in the order asked for.
    // Apart from [audioExecutor], so a slow import never holds up the list.
    internal val storageExecutor = namedExecutor("openwhisper-screen-storage")
    private var automaticUpdateCheckCompleted = false
    private var updateCheckInFlight = false
    // Set by any request that shows a failure, including one that arrives
    // while a silent check runs; cleared when that check finishes.
    private var updateCheckShowsFailure = false
    private var promptedVersionCode: Int? = null
    private var pendingUpdateFile: File? = null
    private var waitingForInstallPermission = false
    // Only the copy of an imported file; its upload is the transcription
    // manager's, so it carries on when Android recreates this screen.
    private var importInFlight = false
    private val transcriptionListener = object : TranscriptionManager.Listener {
        override fun onStarted(job: TranscriptionJob) = refreshRecordings()

        override fun onFinished(job: TranscriptionJob, result: Result<String>) {
            refreshRecordings()
            if (!job.showResultInApp) return
            onStorageThread({ recordingStore.get(job.recordingId) }) { recording ->
                result.fold(
                    onSuccess = { transcript -> showImportedTranscript(transcript, recording) },
                    onFailure = { error -> showAudioFailure(error, recording) },
                )
            }
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        openAiKey = ApiKeySection(R.string.api_key_label, R.string.api_key_hint, SecureApiKeyStore(this))
        geminiKey = ApiKeySection(
            R.string.gemini_key_label, R.string.gemini_key_hint, SecureApiKeyStore(this, SecureApiKeyStore.GEMINI),
        )
        settingsRepository = SettingsRepository(this)
        recordingStore = OpenWhisperApplication.recordings(this)
        transcriptions = OpenWhisperApplication.transcriptions(this)
        savedInstanceState?.getStringArrayList(EXPANDED_TRANSCRIPTS)?.let(expandedTranscriptIds::addAll)
        setContentView(buildContent())
        transcriptions.addListener(transcriptionListener)
        showDictationRecoveryFrom(intent)
    }

    override fun onSaveInstanceState(outState: Bundle) {
        super.onSaveInstanceState(outState)
        outState.putStringArrayList(EXPANDED_TRANSCRIPTS, ArrayList(expandedTranscriptIds))
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        if (UpdateNotifier.isUpdateIntent(intent)) checkForUpdates(showUpToDate = false, showFailure = true)
        showDictationRecoveryFrom(intent)
    }

    override fun onResume() {
        super.onResume()
        refreshStatus()
        refreshRecordings()
        if (waitingForInstallPermission && canInstallPackages()) {
            waitingForInstallPermission = false
            pendingUpdateFile?.takeIf(File::exists)?.let(::launchPackageInstaller)
            return
        }
        if (!automaticUpdateCheckCompleted) {
            // Opened from an update notification: a failed refresh is shown.
            checkForUpdates(showUpToDate = false, showFailure = UpdateNotifier.isUpdateIntent(intent))
        }
    }

    override fun onDestroy() {
        transcriptions.removeListener(transcriptionListener)
        updateExecutor.shutdownNow()
        audioExecutor.shutdownNow()
        // Never interrupted: a retry already tapped is still submitted.
        storageExecutor.shutdown()
        super.onDestroy()
    }

    /**
     * Runs [work] on the storage thread, then [show] with its result on the
     * main thread unless this screen is closing.
     */
    private fun <T> onStorageThread(work: () -> T, show: (T) -> Unit) {
        storageExecutor.execute {
            val result = work()
            runOnUiThread { if (!isFinishing && !isDestroyed) show(result) }
        }
    }

    private fun buildContent(): View {
        val content = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(dp(24), dp(28), dp(24), dp(32))
            setBackgroundColor(Color.rgb(247, 247, 250))
        }

        content.addView(label(getString(R.string.app_name), TITLE_TEXT, sizeSp = 30f))
        content.addView(label(getString(R.string.main_tagline), sizeSp = 16f, paddingTopDp = 8, paddingBottomDp = 24))

        accessibilityStatus = statusRow(getString(R.string.accessibility_service_label))
        content.addView(accessibilityStatus)
        content.addView(button(getString(R.string.enable_accessibility)) {
            startActivity(Intent(Settings.ACTION_ACCESSIBILITY_SETTINGS))
        })

        microphoneStatus = statusRow(getString(R.string.microphone_permission_label), paddingTopDp = 22)
        content.addView(microphoneStatus)
        content.addView(button(getString(R.string.grant_microphone)) { requestAudioPermissions() })

        openAiKey.addTo(content)

        content.addView(Switch(this).apply {
            text = getString(R.string.demo_mode)
            textSize = 16f
            isChecked = settingsRepository.demoMode
            setPadding(0, dp(22), 0, dp(10))
            setOnCheckedChangeListener { _, checked -> settingsRepository.demoMode = checked }
        })
        content.addView(label(getString(R.string.demo_mode_explanation)))

        addProofreading(content)

        content.addView(button(getString(R.string.open_demo)) {
            startActivity(Intent(this, DemoTargetActivity::class.java))
        }.apply { setPadding(0, dp(20), 0, 0) })

        content.addView(button(getString(R.string.check_for_updates)) { checkForUpdates(showUpToDate = true) })

        content.addView(
            label(getString(R.string.audio_and_recovery), HEADING_TEXT, 19f, paddingTopDp = 26, paddingBottomDp = 8),
        )
        content.addView(button(getString(R.string.transcribe_audio_file)) { chooseAudioFile() })
        // Its text is set by importAndTranscribe and showRecordings.
        importStatus = label("", paddingTopDp = 7, paddingBottomDp = 7)
        content.addView(importStatus)
        recordingsContainer = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
        }
        content.addView(recordingsContainer)

        return ScrollView(this).apply { addView(content) }
    }

    @Deprecated("Legacy Activity result API is sufficient for the platform-only UI.")
    override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
        super.onActivityResult(requestCode, resultCode, data)
        if (requestCode == REQUEST_IMPORT_AUDIO && resultCode == RESULT_OK) {
            data?.data?.let(::importAndTranscribe)
        }
    }

    private fun chooseAudioFile() {
        startActivityForResult(
            Intent(Intent.ACTION_OPEN_DOCUMENT).apply {
                addCategory(Intent.CATEGORY_OPENABLE)
                type = "audio/*"
            },
            REQUEST_IMPORT_AUDIO,
        )
    }

    private fun importAndTranscribe(uri: Uri) {
        if (importInFlight) return
        importInFlight = true
        importStatus.text = getString(R.string.saving_audio)
        audioExecutor.execute {
            val imported = runCatching {
                val name = displayName(uri)
                val mimeType = contentResolver.getType(uri) ?: mimeTypeForName(name)
                val extension = name.substringAfterLast('.', "audio")
                val input = contentResolver.openInputStream(uri)
                    ?: error("Android could not open the selected audio file")
                recordingStore.import(name, mimeType, extension, input)
            }
            // Handed over even if this screen has gone meanwhile: the screen
            // Android recreates shows the result.
            val submitted = imported.mapCatching {
                transcriptions.submit(it, TranscriptionOrigin.BULK, showResultInApp = true)
            }
            runOnUiThread {
                if (isFinishing || isDestroyed) return@runOnUiThread
                importInFlight = false
                refreshRecordings()
                submitted.onFailure { error -> showAudioFailure(error, imported.getOrNull()) }
            }
        }
    }

    private fun refreshRecordings() {
        onStorageThread({ recordingStore.list() to transcriptions.runningIds() }) { (recordings, runningIds) ->
            showRecordings(recordings, runningIds)
        }
    }

    private fun showRecordings(recordings: List<StoredRecording>, runningIds: Set<String>) {
        recordingsContainer.removeAllViews()
        importStatus.text = when {
            importInFlight -> getString(R.string.saving_audio)
            else -> recordings
                .firstOrNull { it.id in runningIds }
                ?.let { getString(R.string.transcribing_recording, it.name) }
                .orEmpty()
        }
        if (recordings.isEmpty()) {
            recordingsContainer.addView(
                label(getString(R.string.no_saved_recordings), paddingTopDp = 5, paddingBottomDp = 5),
            )
            return
        }
        recordings.forEach { recording ->
            recordingsContainer.addView(recordingRow(recording, runningIds))
            val transcript = recording.transcript.trim()
            if (transcript.isNotEmpty()) {
                val params = LinearLayout.LayoutParams(
                    LinearLayout.LayoutParams.MATCH_PARENT,
                    LinearLayout.LayoutParams.WRAP_CONTENT,
                ).apply { topMargin = dp(2); bottomMargin = dp(10) }
                recordingsContainer.addView(transcriptPanel(recording, transcript), params)
            }
        }
    }

    private fun recordingRow(recording: StoredRecording, runningIds: Set<String>): LinearLayout {
        val openButton = button(
            getString(
                R.string.saved_recording_format,
                recording.name,
                formatRecordingTime(recording.createdAtMs),
                formatBytes(recording.bytes),
                recording.status,
            ),
        ) { openRawRecording(recording) }.apply {
            gravity = Gravity.START or Gravity.CENTER_VERTICAL
            contentDescription = getString(R.string.open_raw_recording, recording.name)
        }
        val transcribeButton = button(getString(R.string.quick_transcribe)) {
            retranscribeRecording(recording)
        }.apply {
            contentDescription = getString(R.string.retranscribe_recording, recording.name)
            isEnabled = recording.id !in runningIds
        }
        return LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            addView(openButton, LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f))
            addView(transcribeButton)
        }
    }

    /** Saved transcript card under a recording row, matching the desktop preview. */
    private fun transcriptPanel(recording: StoredRecording, transcript: String): View {
        val bg = GradientDrawable().apply { cornerRadius = dp(8).toFloat() }
        val text = label(transcript, TRANSCRIPT_TEXT, sizeSp = 13f).apply { setLineSpacing(0f, 1.25f) }
        val toggle = compactButton(getString(R.string.show_more), Color.TRANSPARENT, SECONDARY_TEXT) {}
        val copy = compactButton(getString(R.string.copy_transcript)) { copyTranscript(transcript) }.apply {
            contentDescription = getString(R.string.copy_transcript_for, recording.name)
        }
        fun isExpanded() = recording.id in expandedTranscriptIds
        toggle.setOnClickListener {
            if (!expandedTranscriptIds.add(recording.id)) expandedTranscriptIds.remove(recording.id)
            styleTranscriptCard(text, bg, toggle, isExpanded())
        }
        styleTranscriptCard(text, bg, toggle, isExpanded())
        // Offer the toggle only while the text is longer than its 3-line
        // preview, which its width decides; text that fits is never expanded.
        text.addOnLayoutChangeListener { _, _, _, _, _, _, _, _, _ ->
            text.post {
                val layout = text.layout ?: return@post
                val fits = layout.lineCount <= COLLAPSED_TRANSCRIPT_LINES &&
                    layout.getEllipsisCount(layout.lineCount - 1) == 0
                toggle.visibility = if (fits) View.GONE else View.VISIBLE
                if (fits && expandedTranscriptIds.remove(recording.id)) styleTranscriptCard(text, bg, toggle, false)
            }
        }
        val actions = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            setPadding(0, dp(4), 0, 0)
            addView(toggle)
            addView(View(this@MainActivity), LinearLayout.LayoutParams(0, 0, 1f))
            addView(copy)
        }
        return LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            background = bg
            setPadding(dp(12), dp(10), dp(12), dp(10))
            addView(text)
            addView(actions)
        }
    }

    private fun styleTranscriptCard(text: TextView, bg: GradientDrawable, toggle: Button, expanded: Boolean) {
        text.maxLines = if (expanded) Int.MAX_VALUE else COLLAPSED_TRANSCRIPT_LINES
        text.ellipsize = if (expanded) null else TextUtils.TruncateAt.END
        text.setTextColor(if (expanded) TITLE_TEXT else TRANSCRIPT_TEXT)
        bg.setColor(if (expanded) EXPANDED_CARD_BG else CARD_BG)
        bg.setStroke(dp(1), if (expanded) EXPANDED_CARD_BORDER else CARD_BORDER)
        toggle.text = getString(if (expanded) R.string.show_less else R.string.show_more)
    }

    private fun compactButton(
        text: CharSequence,
        bgColor: Int? = null,
        textColor: Int? = null,
        onClick: () -> Unit,
    ) = button(text, onClick).apply {
        textSize = 12f
        minHeight = 0
        minimumHeight = 0
        minWidth = 0
        minimumWidth = 0
        setPadding(dp(if (bgColor == null) 12 else 0), dp(6), dp(if (bgColor == null) 12 else 8), dp(6))
        stateListAnimator = null
        elevation = 0f
        if (bgColor != null) {
            setBackgroundColor(bgColor)
        } else {
            background = GradientDrawable().apply {
                cornerRadius = dp(6).toFloat()
                setColor(COPY_BUTTON_BG)
                setStroke(dp(1), CARD_BORDER)
            }
        }
        textColor?.let(::setTextColor)
    }

    private fun retranscribeRecording(recording: StoredRecording) {
        // A recording already being transcribed (by the overlay, say) is not
        // sent again; its result shows here when it ends.
        onStorageThread({
            val submitted = runCatching {
                transcriptions.submit(recording, TranscriptionOrigin.BULK, showResultInApp = true)
            }
            // Cleanup may have deleted it since the list was shown.
            submitted to (submitted.isFailure && recordingStore.get(recording.id) == null)
        }) { (submitted, gone) ->
            submitted.onFailure { error ->
                if (gone) refreshRecordings()
                showAudioFailure(error, recording.takeUnless { gone })
            }
        }
    }

    private fun showImportedTranscript(transcript: String, recording: StoredRecording?) {
        AlertDialog.Builder(this)
            .setTitle(R.string.transcription_complete)
            .setMessage(transcript)
            .setPositiveButton(R.string.copy_transcript) { _, _ ->
                copyTranscript(transcript)
            }
            .setNeutralButton(R.string.view_raw_audio) { _, _ ->
                recording?.let(::openRawRecording)
            }
            .setNegativeButton(android.R.string.cancel, null)
            .show()
    }

    private fun showAudioFailure(error: Throwable, recording: StoredRecording?) {
        val detail = error.message?.takeIf { it.isNotBlank() } ?: "Transcription failed"
        AlertDialog.Builder(this)
            .setTitle(R.string.transcription_failed)
            .setMessage(
                if (recording == null) detail
                else getString(R.string.transcription_failed_saved, detail),
            )
            .setPositiveButton(android.R.string.ok, null)
            .apply {
                if (recording != null) {
                    setNeutralButton(R.string.view_raw_audio) { _, _ -> openRawRecording(recording) }
                }
            }
            .show()
    }

    private fun openRawRecording(recording: StoredRecording) {
        val intent = viewIntent(recordingStore.file(recording), recording.mimeType)
        runCatching { startActivity(intent) }.onFailure {
            startActivity(
                Intent.createChooser(
                    Intent(Intent.ACTION_SEND).apply {
                        type = recording.mimeType
                        putExtra(Intent.EXTRA_STREAM, intent.data)
                        addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
                    },
                    getString(R.string.view_raw_audio),
                ),
            )
        }
    }

    private fun displayName(uri: Uri): String {
        contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use {
            if (it.moveToFirst()) return it.getString(0)
        }
        return uri.lastPathSegment ?: "Imported audio"
    }

    private fun mimeTypeForName(name: String): String = when {
        name.endsWith(".wav", true) -> "audio/wav"
        name.endsWith(".mp3", true) -> "audio/mpeg"
        name.endsWith(".m4a", true) -> "audio/x-m4a"
        name.endsWith(".mp4", true) -> "audio/mp4"
        name.endsWith(".ogg", true) -> "audio/ogg"
        else -> "audio/webm"
    }

    internal fun formatRecordingTime(createdAtMs: Long): String = DateUtils.formatDateTime(
        this,
        createdAtMs,
        DateUtils.FORMAT_SHOW_DATE or DateUtils.FORMAT_SHOW_TIME or
            DateUtils.FORMAT_ABBREV_MONTH or DateUtils.FORMAT_NO_YEAR,
    )

    private fun formatBytes(bytes: Long): String {
        val kilobytes = Math.round(bytes / 1024.0).coerceAtLeast(1)
        return if (kilobytes < 1024) "$kilobytes KB" else String.format("%.1f MB", bytes / (1024.0 * 1024.0))
    }

    private fun statusRow(text: String, paddingTopDp: Int = 0) =
        label(text, HEADING_TEXT, 17f, paddingTopDp, paddingBottomDp = 8)

    /** A text line in [color]; with no [sizeSp] it keeps the platform's default size. */
    private fun label(
        text: CharSequence,
        color: Int = SECONDARY_TEXT,
        sizeSp: Float? = null,
        paddingTopDp: Int = 0,
        paddingBottomDp: Int = 0,
    ) = TextView(this).apply {
        this.text = text
        sizeSp?.let { textSize = it }
        setTextColor(color)
        setPadding(0, dp(paddingTopDp), 0, dp(paddingBottomDp))
    }

    /**
     * A button showing [text] as written: the theme's default would capitalise
     * it. Set here, not in the theme, so dialog buttons keep their capitals.
     */
    private fun button(text: CharSequence, onClick: () -> Unit) = Button(this).apply {
        this.text = text
        isAllCaps = false
        setOnClickListener { onClick() }
    }

    private fun requestAudioPermissions() {
        val permissions = mutableListOf(Manifest.permission.RECORD_AUDIO)
        if (Build.VERSION.SDK_INT >= 33) permissions += Manifest.permission.POST_NOTIFICATIONS
        requestPermissions(permissions.toTypedArray(), REQUEST_AUDIO)
    }

    private fun refreshStatus() {
        accessibilityStatus.text = statusText(
            R.string.accessibility_service_label,
            if (isAccessibilityServiceEnabled()) R.string.enabled else R.string.not_enabled,
        )
        microphoneStatus.text = statusText(
            R.string.microphone_permission_label,
            if (checkSelfPermission(Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED) {
                R.string.granted
            } else {
                R.string.not_granted
            },
        )
        openAiKey.refresh()
        geminiKey.refresh()
    }

    /** The spelling and grammar switch; its Gemini key shows only while it is on. */
    private fun addProofreading(content: LinearLayout) {
        val keyRows = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            visibility = visibleWhen(settingsRepository.proofreading)
        }
        geminiKey.addTo(keyRows)
        content.addView(Switch(this).apply {
            text = getString(R.string.proofreading)
            textSize = 16f
            isChecked = settingsRepository.proofreading
            setPadding(0, dp(22), 0, dp(10))
            setOnCheckedChangeListener { _, checked ->
                settingsRepository.proofreading = checked
                keyRows.visibility = visibleWhen(checked)
            }
        })
        content.addView(label(getString(R.string.proofreading_explanation)))
        content.addView(keyRows)
    }

    private fun visibleWhen(on: Boolean) = if (on) View.VISIBLE else View.GONE

    /** An API key's status, its field, and the Clear and Save buttons. */
    private inner class ApiKeySection(private val name: Int, private val hint: Int, private val store: SecureApiKeyStore) {
        private val status = statusRow(getString(name), paddingTopDp = 22)

        // Its text is set by refresh.
        private val field = EditText(this@MainActivity).apply {
            hint = getString(this@ApiKeySection.hint)
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_PASSWORD
            importantForAutofill = View.IMPORTANT_FOR_AUTOFILL_NO_EXCLUDE_DESCENDANTS
            contentDescription = getString(name)
        }

        // True until the field has shown the saved key, or Save or Clear has
        // replaced it. Save must not delete that key as an empty one; Clear does.
        private var fieldLacksSavedKey = true

        fun addTo(content: LinearLayout) {
            content.addView(status)
            content.addView(field)
            content.addView(LinearLayout(this@MainActivity).apply {
                orientation = LinearLayout.HORIZONTAL
                gravity = Gravity.END
                addView(button(getString(R.string.clear)) {
                    store.clear()
                    fieldLacksSavedKey = false
                    field.text.clear()
                    refresh()
                })
                addView(button(getString(R.string.save_securely)) { save() })
            })
        }

        private fun save() {
            if (!fieldLacksSavedKey || field.text.isNotBlank()) {
                runCatching { store.save(field.text.toString()) }
                    .onSuccess {
                        fieldLacksSavedKey = false
                        field.setText(field.text.toString().trim())
                        field.setSelection(field.text.length)
                    }
                    .onFailure {
                        showMessage(R.string.api_key_save_failed_title, getString(R.string.api_key_save_failed_message))
                    }
            }
            refresh()
        }

        fun refresh() = onStorageThread({ runCatching { store.load() } }) { loaded ->
            val state = when {
                loaded.isFailure -> R.string.saved_but_unreadable
                loaded.getOrNull() == null -> R.string.not_saved
                else -> R.string.saved_securely
            }
            status.text = statusText(name, state)
            // Never over or under what the user is entering.
            if (fieldLacksSavedKey && loaded.isSuccess && field.text.isEmpty() && !field.isFocused) {
                field.setText(loaded.getOrNull().orEmpty())
                fieldLacksSavedKey = false
            }
        }
    }

    /** One status row's text, such as "Microphone permission: granted". */
    private fun statusText(label: Int, state: Int) =
        getString(R.string.status_format, getString(label), getString(state))

    private fun isAccessibilityServiceEnabled(): Boolean {
        val manager = getSystemService(AccessibilityManager::class.java)
        return manager
            .getEnabledAccessibilityServiceList(AccessibilityServiceInfo.FEEDBACK_ALL_MASK)
            .any { info ->
                info.resolveInfo.serviceInfo.packageName == packageName &&
                    info.resolveInfo.serviceInfo.name == OpenWhisperAccessibilityService::class.java.name
            }
    }

    private fun checkForUpdates(showUpToDate: Boolean, showFailure: Boolean = showUpToDate) {
        if (showFailure) updateCheckShowsFailure = true
        if (updateCheckInFlight) return
        updateCheckInFlight = true
        updateExecutor.execute {
            val result = runCatching { updateClient.findUpdate(BuildConfig.VERSION_CODE) }
            runOnUiThread {
                updateCheckInFlight = false
                automaticUpdateCheckCompleted = true
                val reportFailure = updateCheckShowsFailure
                updateCheckShowsFailure = false
                if (isFinishing || isDestroyed) return@runOnUiThread
                result.fold(
                    onSuccess = { update ->
                        if (update != null) showUpdatePrompt(update)
                        else if (showUpToDate) showMessage(
                            R.string.up_to_date_title,
                            getString(R.string.up_to_date_message),
                        )
                    },
                    onFailure = {
                        if (reportFailure) showMessage(
                            R.string.update_failed_title,
                            getString(R.string.update_failed_message),
                        )
                    },
                )
            }
        }
    }

    private fun showUpdatePrompt(update: UpdateManifest) {
        if (promptedVersionCode == update.versionCode) return
        promptedVersionCode = update.versionCode
        val message = buildString {
            append(getString(R.string.update_available_message, update.versionName))
            if (update.releaseNotes.isNotBlank()) {
                append("\n\n")
                append(update.releaseNotes)
            }
        }
        AlertDialog.Builder(this)
            .setTitle(R.string.update_available_title)
            .setMessage(message)
            .setPositiveButton(R.string.update_now) { _, _ -> downloadUpdate(update) }
            .setNegativeButton(R.string.later, null)
            .show()
    }

    private fun downloadUpdate(update: UpdateManifest) {
        val progress = AlertDialog.Builder(this)
            .setTitle(R.string.update_available_title)
            .setMessage(R.string.downloading_update)
            .setCancelable(false)
            .show()
        updateExecutor.execute {
            val destination = File(File(cacheDir, "updates"), "OpenWhisper-Android.apk")
            val result = runCatching { updateClient.download(update, destination) }
            runOnUiThread {
                progress.dismiss()
                if (isFinishing || isDestroyed) return@runOnUiThread
                result.fold(
                    onSuccess = { file ->
                        pendingUpdateFile = file
                        requestInstallOrLaunch(file)
                    },
                    onFailure = {
                        showMessage(R.string.update_failed_title, getString(R.string.update_failed_message))
                    },
                )
            }
        }
    }

    private fun requestInstallOrLaunch(file: File) {
        if (canInstallPackages()) {
            launchPackageInstaller(file)
            return
        }
        AlertDialog.Builder(this)
            .setTitle(R.string.update_ready_title)
            .setMessage(R.string.allow_updates_message)
            .setPositiveButton(R.string.open_settings) { _, _ ->
                waitingForInstallPermission = true
                startActivity(
                    Intent(
                        Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES,
                        Uri.parse("package:$packageName"),
                    ),
                )
            }
            .setNegativeButton(R.string.later, null)
            .show()
    }

    private fun canInstallPackages(): Boolean = packageManager.canRequestPackageInstalls()

    private fun launchPackageInstaller(file: File) {
        startActivity(viewIntent(file, "application/vnd.android.package-archive"))
    }

    /** Opens [file] in another app through this app's file provider. */
    private fun viewIntent(file: File, mimeType: String): Intent =
        Intent(Intent.ACTION_VIEW).apply {
            setDataAndType(FileProvider.getUriForFile(this@MainActivity, "$packageName.updates", file), mimeType)
            addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
        }

    private fun showMessage(title: Int, message: CharSequence) {
        AlertDialog.Builder(this)
            .setTitle(title)
            .setMessage(message)
            .setPositiveButton(android.R.string.ok, null)
            .show()
    }

    private fun showDictationRecoveryFrom(source: Intent) {
        val error = source.getStringExtra(EXTRA_DICTATION_ERROR) ?: return
        source.removeExtra(EXTRA_DICTATION_ERROR)
        window.decorView.post {
            if (isFinishing || isDestroyed) return@post
            showMessage(R.string.dictation_recovery_title, getString(R.string.dictation_recovery_message, error))
        }
    }

    companion object {
        const val EXTRA_DICTATION_ERROR = "com.openwhisper.android.extra.DICTATION_ERROR"
        private val TITLE_TEXT = Color.rgb(24, 24, 32)
        private val HEADING_TEXT = Color.rgb(35, 35, 45)
        private val SECONDARY_TEXT = Color.rgb(82, 82, 96)
        private val TRANSCRIPT_TEXT = Color.rgb(52, 52, 66)
        private val CARD_BG = Color.rgb(255, 255, 255)
        private val CARD_BORDER = Color.rgb(218, 220, 228)
        private val COPY_BUTTON_BG = Color.rgb(242, 244, 247)
        private val EXPANDED_CARD_BG = Color.rgb(240, 250, 245)
        private val EXPANDED_CARD_BORDER = Color.rgb(120, 200, 165)
        private const val COLLAPSED_TRANSCRIPT_LINES = 3
        private const val EXPANDED_TRANSCRIPTS = "expanded_transcripts"
        private const val REQUEST_AUDIO = 100
        const val REQUEST_IMPORT_AUDIO = 101
    }
}
