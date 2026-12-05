"""CLI token-output tests using a synthetic token only."""

from __future__ import annotations

import contextlib
import io
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

import run_observer
from observer.config import ObserverConfig


class FakeConsent:
    token = "synthetic-test-token-never-print-to-test-log"

    def __init__(self, config):
        self.config = config
        self.token_file = config.token_file

    def api_token(self):
        return self.token


class FakeObserver:
    def __init__(self, _config):
        pass

    def start(self):
        pass

    def stop(self):
        pass


class RunObserverTokenTests(unittest.TestCase):
    def test_startup_prints_token_path_not_token(self):
        with tempfile.TemporaryDirectory() as temp_dir:
            output = io.StringIO()
            with (
                patch.object(sys, "argv", [
                    "run_observer.py", "--data-dir", temp_dir, "--run-seconds", "1",
                ]),
                patch.object(run_observer, "ConsentStore", FakeConsent),
                patch.object(run_observer, "VisualObserver", FakeObserver),
                patch.object(run_observer.time, "sleep", lambda _seconds: None),
                contextlib.redirect_stdout(output),
            ):
                self.assertEqual(run_observer.main(), 0)

            captured = output.getvalue()
            self.assertIn(str(Path(temp_dir) / "api-token.txt"), captured)
            self.assertNotIn(FakeConsent.token, captured)

    def test_show_token_is_explicit_opt_in(self):
        with tempfile.TemporaryDirectory() as temp_dir:
            output = io.StringIO()
            with (
                patch.object(sys, "argv", [
                    "run_observer.py", "--data-dir", temp_dir, "--show-token",
                ]),
                patch.object(run_observer, "ConsentStore", FakeConsent),
                contextlib.redirect_stdout(output),
            ):
                self.assertEqual(run_observer.main(), 0)

            self.assertEqual(output.getvalue().strip(), FakeConsent.token)


if __name__ == "__main__":
    unittest.main(verbosity=2)
