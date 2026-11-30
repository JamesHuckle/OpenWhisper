package com.openwhisper.android

import java.util.concurrent.ExecutorService
import java.util.concurrent.Executors

/**
 * A single-thread executor whose thread is called [name]. Its thread is a
 * daemon when [daemon] is true; otherwise it takes the daemon status of the
 * thread that first submits work.
 */
internal fun namedExecutor(name: String, daemon: Boolean = false): ExecutorService =
    Executors.newSingleThreadExecutor { task ->
        Thread(task, name).apply { if (daemon) isDaemon = true }
    }
