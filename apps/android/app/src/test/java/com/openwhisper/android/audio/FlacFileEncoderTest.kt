package com.openwhisper.android.audio

import com.openwhisper.android.transcription.UploadAudio
import java.io.ByteArrayOutputStream
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertThrows
import org.junit.Test

class FlacFileEncoderTest {
    private val header = "fLaC and its metadata".encodeToByteArray()
    private val frames = List(40) { index -> ByteArray(5_000 + index) { (it % 251).toByte() } }
    private val flac = frames.fold(header) { file, frame -> file + frame }

    @Test
    fun aHeaderTheEncoderGaveFirstIsSentOnce() {
        assertEveryTrySendsTheFlac(listOf(header) + frames)
        // Nor does it matter how the encoder splits it, or an empty block.
        val split = listOf(ByteArray(0), header.copyOf(2), header.copyOfRange(2, header.size))
        assertEveryTrySendsTheFlac(split + frames + ByteArray(0))
    }

    @Test
    fun aHeaderOnlyInTheOutputFormatIsSentFirst() {
        assertEveryTrySendsTheFlac(frames)
    }

    @Test
    fun withoutAnyHeaderItIsNotFlac() {
        for (formatHeader in listOf(null, ByteArray(0), header.copyOf(4), "OggS1234".encodeToByteArray())) {
            assertThrows(IllegalStateException::class.java) {
                FlacFileEncoder.withStreamHeader(frames, formatHeader)
            }
        }
    }

    private fun assertEveryTrySendsTheFlac(encoderBlocks: List<ByteArray>) {
        val upload = UploadAudio.flac(FlacFileEncoder.withStreamHeader(encoderBlocks, header))
        assertEquals(flac.size.toLong(), upload.size)
        repeat(2) {
            val sent = ByteArrayOutputStream().also { upload.writeTo(it) {} }.toByteArray()
            assertArrayEquals(flac, sent)
        }
    }
}
