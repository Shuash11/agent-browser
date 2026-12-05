"""Regression tests for action-verification frame baselines."""

from __future__ import annotations

import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from observer.capture import CaptureService, Frame
from observer.config import ObserverConfig
from observer.consent import ConsentStore
from observer.status import StatusMonitor
from PIL import Image


class CaptureBaselineTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.config = ObserverConfig(data_dir=Path(self.tmp.name))
        self.capture = CaptureService(
            self.config, ConsentStore(self.config), StatusMonitor(self.config)
        )

    def tearDown(self):
        self.tmp.cleanup()

    def set_frame(self, shade: int, captured_at: str) -> None:
        image = Image.new("RGB", (8, 8), (shade, shade, shade))
        with self.capture._lock:
            self.capture._frame = Frame(image, captured_at)

    def test_region_delta_advances_baseline_after_each_comparison(self):
        self.set_frame(0, "frame-1")
        first = self.capture.region_delta()
        self.assertFalse(first["available"])
        self.assertEqual(first["reason"], "no previous frame")

        self.set_frame(100, "frame-2")
        second = self.capture.region_delta()
        self.assertTrue(second["available"])
        self.assertEqual(second["mean_delta"], 100.0)

        self.set_frame(200, "frame-3")
        third = self.capture.region_delta()
        self.assertTrue(third["available"])
        # Compare against frame 2 (100), not the stale first frame (0).
        self.assertEqual(third["mean_delta"], 100.0)

    def test_region_delta_without_capture_is_unavailable(self):
        result = self.capture.region_delta()
        self.assertFalse(result["available"])
        self.assertEqual(result["reason"], "no frame captured")

    def test_observation_permission_respects_consent_pause_and_exclusions(self):
        self.capture.foreground_app = lambda: "Browser"
        self.assertFalse(self.capture.observation_permitted())

        self.capture.consent.grant()
        self.assertTrue(self.capture.observation_permitted())

        self.capture.pause()
        self.assertFalse(self.capture.observation_permitted())
        self.capture.resume()
        self.assertTrue(self.capture.observation_permitted())

        self.capture.foreground_app = lambda: "1Password"
        self.assertFalse(self.capture.observation_permitted())


if __name__ == "__main__":
    unittest.main(verbosity=2)
