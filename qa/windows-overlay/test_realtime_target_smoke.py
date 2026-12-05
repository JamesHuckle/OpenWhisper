"""Run with: python -m unittest discover -s qa/windows-overlay"""

from __future__ import annotations

import importlib.util
import os
import tempfile
import unittest
from pathlib import Path

_SPEC = importlib.util.spec_from_file_location(
    "realtime_target_smoke", Path(__file__).with_name("realtime-target-smoke.py")
)
smoke = importlib.util.module_from_spec(_SPEC)
_SPEC.loader.exec_module(smoke)


class DictatedIntoTests(unittest.TestCase):
    """The smoke test passes only when the words reach the target field."""

    def test_new_words_in_the_field_pass_whatever_the_punctuation(self) -> None:
        self.assertTrue(smoke.dictated_into("Notes: ", "Notes: Hello, world!", "hello world"))

    def test_an_unchanged_field_fails_even_when_it_already_held_the_words(self) -> None:
        self.assertFalse(smoke.dictated_into("hello world", "hello world", "hello world"))
        self.assertFalse(smoke.dictated_into("", "", "hello world"))

    def test_other_text_does_not_count(self) -> None:
        self.assertFalse(smoke.dictated_into("", "Goodbye world.", "hello world"))

    def test_a_second_copy_of_the_words_counts(self) -> None:
        self.assertTrue(smoke.dictated_into("Hello world.", "Hello world. Hello, world.", "hello world"))

    def test_expected_text_needs_a_word(self) -> None:
        with self.assertRaises(ValueError):
            smoke.dictated_into("", "text", " ... ")


class StandardFallbackTests(unittest.TestCase):
    """The smoke test fails when the app log shows Live fell back to Standard."""

    def test_each_fallback_the_app_logs_is_found(self) -> None:
        log = "\n".join(
            [
                "[transcriber] live connection failed=timed out; using Standard",
                '[transcriber] finalize session_id="s-1" live audio was not all sent=closed',
                '[transcriber] finalize session_id="s-1" using Standard',
                '[transcriber] finalize session_id="s-1" live failed=closed; using Standard',
            ]
        )
        self.assertEqual(len(smoke.standard_fallback_lines(log)), 3)

    def test_a_live_dictation_has_no_fallback(self) -> None:
        log = '[frontend] finalized session=s-1\n[transcriber] finalize session_id="s-1" done'
        self.assertEqual(smoke.standard_fallback_lines(log), [])

    def test_only_what_the_run_logged_is_read(self) -> None:
        with tempfile.TemporaryDirectory() as folder:
            path = os.path.join(folder, "openwhisper.log")
            with open(path, "w", encoding="utf-8") as log:
                log.write("[transcriber] live failed=old; using Standard\n")
            size = smoke.log_size(path)
            with open(path, "a", encoding="utf-8") as log:
                log.write("[frontend] finalized session=s-1\n")
            self.assertEqual(smoke.log_since(path, size), "[frontend] finalized session=s-1\n")

    def test_a_missing_or_rotated_log_fails_the_run(self) -> None:
        with tempfile.TemporaryDirectory() as folder:
            path = os.path.join(folder, "openwhisper.log")
            with self.assertRaises(SystemExit):
                smoke.log_since(path, 0)
            with open(path, "w", encoding="utf-8") as log:
                log.write("new file\n")
            with self.assertRaises(SystemExit):
                smoke.log_since(path, 1000)


if __name__ == "__main__":
    unittest.main()
