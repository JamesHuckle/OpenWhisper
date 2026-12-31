package com.openwhisper.android.demo

import android.app.Activity
import android.os.Bundle
import android.webkit.JavascriptInterface
import android.webkit.WebView
import java.io.File

/**
 * Shows the web page in [EXTRA_HTML] and saves what its script reports in [report]. It runs
 * in its own process, as browsers do: a web page in the accessibility service's process
 * cannot answer the keyboard connection while the service's main thread waits for it.
 */
class WebBoxActivity : Activity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setContentView(WebView(this).apply {
            settings.javaScriptEnabled = true
            addJavascriptInterface(Reporter(report(filesDir)), "reporter")
            loadDataWithBaseURL(null, intent.getStringExtra(EXTRA_HTML).orEmpty(), "text/html", "utf-8", null)
        })
    }

    private class Reporter(private val file: File) {
        @JavascriptInterface
        fun report(state: String) = file.writeText(state)
    }

    companion object {
        const val EXTRA_HTML = "html"
        fun report(filesDir: File) = File(filesDir, "web-box-report.txt")
    }
}
