"""Mocked UI Automation tests for window scoping and exclusions."""

from __future__ import annotations

import sys
import tempfile
import types
import unittest
from pathlib import Path
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from observer.config import ObserverConfig
from observer.perception import UIAPerception
from observer.state import StateTracker


class Rect:
    def __init__(self, left=10, top=20, right=110, bottom=50):
        self.left = left
        self.top = top
        self.right = right
        self.bottom = bottom


class FakeControl:
    def __init__(
        self,
        name,
        kind,
        handle=0,
        process_id=1,
        children=None,
        runtime_id=None,
        offscreen=False,
        fail_children=False,
    ):
        self.Name = name
        self.ControlTypeName = kind
        self.NativeWindowHandle = handle
        self.ProcessId = process_id
        self.BoundingRectangle = Rect()
        self.IsOffscreen = offscreen
        self.AutomationId = "shared-id"
        self.IsPassword = False
        self._children = children or []
        self._runtime_id = runtime_id or [1]
        self._fail_children = fail_children

    def GetChildren(self):
        if self._fail_children:
            raise AssertionError("excluded window must not be traversed")
        return self._children

    def GetRuntimeId(self):
        return self._runtime_id


class PerceptionTests(unittest.TestCase):
    def test_same_title_windows_have_distinct_element_keys(self):
        first_button = FakeControl("Continue", "ButtonControl", runtime_id=[8, 1])
        second_button = FakeControl("Continue", "ButtonControl", runtime_id=[8, 1])
        first = FakeControl("Same title", "WindowControl", handle=101, process_id=11,
                            children=[first_button])
        second = FakeControl("Same title", "WindowControl", handle=202, process_id=12,
                             children=[second_button])
        desktop = FakeControl("Desktop", "PaneControl", children=[first, second])
        fake = types.ModuleType("uiautomation")
        fake.GetRootControl = lambda: desktop

        with patch.dict(sys.modules, {"uiautomation": fake}):
            observer = UIAPerception(time_budget_ms=1000)
            elements = observer.perceive_all()

        self.assertEqual(len(elements), 2)
        self.assertNotEqual(elements[0].element_key, elements[1].element_key)
        self.assertEqual({element.window_title for element in elements}, {"Same title"})
        self.assertEqual({element.window_id for element in elements}, {"11:65", "12:ca"})
        tracker = StateTracker(ObserverConfig(data_dir=Path(tempfile.gettempdir())))
        tracker.update(elements, elements[0].observed_at, "Same title", {"width": 1, "height": 1})
        self.assertEqual(len(tracker.get_state()["visible_elements"]), 2)

    def test_configured_excluded_window_is_not_traversed(self):
        excluded = FakeControl(
            "KeePass Password Manager", "WindowControl", handle=303, fail_children=True
        )
        included_button = FakeControl("Continue", "ButtonControl", runtime_id=[9])
        included = FakeControl("Browser", "WindowControl", handle=404, children=[included_button])
        desktop = FakeControl("Desktop", "PaneControl", children=[excluded, included])
        fake = types.ModuleType("uiautomation")
        fake.GetRootControl = lambda: desktop

        with patch.dict(sys.modules, {"uiautomation": fake}):
            observer = UIAPerception(excluded_apps=["keepass"], time_budget_ms=1000)
            elements = observer.perceive_all()

        self.assertEqual([element.name for element in elements], ["Continue"])
        self.assertEqual(observer.last_scan_windows, 1)
        self.assertEqual(observer.last_scan_window_count, 1)
        self.assertTrue(observer.last_scan_complete)
        self.assertIsNone(observer.last_scan_error)

    def test_import_failure_is_reported_as_incomplete_scan(self):
        with patch.dict(sys.modules, {"uiautomation": None}):
            observer = UIAPerception(time_budget_ms=1000)
            elements = observer.perceive_all()

        self.assertEqual(elements, [])
        self.assertFalse(observer.last_scan_complete)
        self.assertIn("import failed", observer.last_scan_error)

    def test_top_level_enumeration_failure_is_reported(self):
        fake = types.ModuleType("uiautomation")
        fake.GetRootControl = lambda: (_ for _ in ()).throw(
            RuntimeError("root failed")
        )
        with patch.dict(sys.modules, {"uiautomation": fake}):
            observer = UIAPerception(time_budget_ms=1000)
            elements = observer.perceive_all()

        self.assertEqual(elements, [])
        self.assertFalse(observer.last_scan_complete)
        self.assertIn("enumeration failed", observer.last_scan_error)

    def test_child_traversal_failure_is_reported(self):
        window = FakeControl(
            "Browser", "WindowControl", handle=505,
            children=[FakeControl("Broken", "ButtonControl", fail_children=True)],
        )
        desktop = FakeControl("Desktop", "PaneControl", children=[window])
        fake = types.ModuleType("uiautomation")
        fake.GetRootControl = lambda: desktop

        with patch.dict(sys.modules, {"uiautomation": fake}):
            observer = UIAPerception(time_budget_ms=1000)
            elements = observer.perceive_all()

        self.assertEqual(len(elements), 1)
        self.assertFalse(observer.last_scan_complete)
        self.assertIn("child traversal failed", observer.last_scan_error)
        self.assertEqual(observer._cache, {})

    def test_hwndless_window_identity_uses_runtime_id_across_enumeration_order(self):
        first = FakeControl("Same title", "WindowControl", runtime_id=[41, 7])
        second = FakeControl("Same title", "WindowControl", runtime_id=[42, 8])
        desktop = FakeControl("Desktop", "PaneControl", children=[first, second])
        fake = types.ModuleType("uiautomation")
        fake.GetRootControl = lambda: desktop

        with patch.dict(sys.modules, {"uiautomation": fake}):
            observer = UIAPerception(time_budget_ms=1000)
            first_ids = [window_id for window_id, _title, _window in observer.visible_windows()]
            desktop._children = [second, first]
            second_ids = [window_id for window_id, _title, _window in observer.visible_windows()]

        self.assertEqual(set(first_ids), set(second_ids))
        self.assertEqual(len(set(first_ids)), 2)
        self.assertEqual(first_ids, ["1:runtime:41.7", "1:runtime:42.8"])

    def test_node_budget_counts_visited_controls(self):
        children = [
            FakeControl(f"Button {index}", "ButtonControl", runtime_id=[90, index])
            for index in range(5)
        ]
        window = FakeControl(
            "Browser", "WindowControl", handle=606, children=children
        )
        desktop = FakeControl("Desktop", "PaneControl", children=[window])
        fake = types.ModuleType("uiautomation")
        fake.GetRootControl = lambda: desktop

        with patch.dict(sys.modules, {"uiautomation": fake}):
            observer = UIAPerception(max_nodes=2, time_budget_ms=1000)
            elements = observer.perceive_all()

        self.assertEqual(len(elements), 2)
        self.assertEqual(observer.last_scan_nodes, 2)
        self.assertFalse(observer.last_scan_complete)


if __name__ == "__main__":
    unittest.main(verbosity=2)
