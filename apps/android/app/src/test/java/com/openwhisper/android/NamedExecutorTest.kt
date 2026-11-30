package com.openwhisper.android

import java.util.concurrent.Callable
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class NamedExecutorTest {
    @Test
    fun itsThreadHasTheGivenName() {
        val executor = namedExecutor("openwhisper-test")
        try {
            assertEquals("openwhisper-test", executor.submit(Callable { Thread.currentThread().name }).get())
        } finally {
            executor.shutdownNow()
        }
    }

    @Test
    fun aDaemonExecutorRunsOnADaemonThread() {
        val executor = namedExecutor("openwhisper-test", daemon = true)
        try {
            assertTrue(executor.submit(Callable { Thread.currentThread().isDaemon }).get())
        } finally {
            executor.shutdownNow()
        }
    }

    @Test
    fun anOrdinaryExecutorTakesTheDaemonStatusOfTheThreadThatStartsIt() {
        val executor = namedExecutor("openwhisper-test")
        // The executor's thread starts on the first task, from a daemon thread.
        val daemonSubmitter = Executors.newSingleThreadExecutor { task ->
            Thread(task).apply { isDaemon = true }
        }
        try {
            val ranOnDaemon = daemonSubmitter.submit(Callable {
                executor.submit(Callable { Thread.currentThread().isDaemon })
            }).get().get(5, TimeUnit.SECONDS)
            assertTrue(ranOnDaemon)
        } finally {
            executor.shutdownNow()
            daemonSubmitter.shutdownNow()
        }
    }
}
