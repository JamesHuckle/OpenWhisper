package com.openwhisper.android

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.os.Build
import android.widget.Toast

/** Puts [transcript] on the clipboard under OpenWhisper's transcript label. */
internal fun Context.copyTranscript(transcript: String) {
    getSystemService(ClipboardManager::class.java)
        .setPrimaryClip(ClipData.newPlainText(getString(R.string.clipboard_transcript_label), transcript))
    // Android 13 and newer confirm every copy themselves.
    if (Build.VERSION.SDK_INT <= Build.VERSION_CODES.S_V2) {
        Toast.makeText(this, R.string.transcript_copied, Toast.LENGTH_SHORT).show()
    }
}
