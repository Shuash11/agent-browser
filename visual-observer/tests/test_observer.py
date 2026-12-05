"""Stdlib unit tests for Visual Observer (no pytest dependency)."""

from __future__ import annotations

import sys
import tempfile
import time
import types
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from observer.capture import Frame
from observer.change import ChangeDetector
from observer.config import ObserverConfig
from observer.consent import ConsentStore
from observer.events import EventBus, matches
from observer.consent import utc_now
from observer.memory import MemoryStore
from observer.perception import ElementObservation, UIAPerception
from observer.service import VisualObserver
from observer.state import StateTracker
from PIL import Image


class ObserverTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.cfg = ObserverConfig(data_dir=Path(self.tmp.name))
        self.cfg.ensure_dirs()

    def tearDown(self):
        self.tmp.cleanup()

    def test_consent_required(self):
        consent = ConsentStore(self.cfg)
        self.assertFalse(consent.is_active())
        consent.grant()
        self.assertTrue(consent.is_active())
        consent.revoke()
        self.assertFalse(consent.is_active())

    def test_change_detector(self):
        detector = ChangeDetector(self.cfg)
        a = Image.new("RGB", (120, 80), (10, 10, 10))
        first = detector.detect(a)
        self.assertTrue(first.changed)
        second = detector.detect(a)
        self.assertFalse(second.changed)
        b = Image.new("RGB", (120, 80), (10, 10, 10))
        b.paste((250, 250, 250), (10, 10, 60, 50))
        third = detector.detect(b)
        self.assertTrue(third.changed)
        self.assertIsNotNone(third.region)

    def test_state_freshness_and_redaction(self):
        tracker = StateTracker(self.cfg)
        element = ElementObservation(
            element_key="uia:Edit:pw", element_type="Edit", name="[password field]",
            bounds=[10, 20, 100, 30], source="uia",
            observed_at="2026-01-01T00:00:00.000Z", confidence=None, redacted=True,
        )
        events = tracker.update([element], element.observed_at, "TestApp",
                                {"width": 1920, "height": 1080})
        self.assertIn("element_appeared", [e["type"] for e in events])
        state = tracker.get_state()
        self.assertEqual(state["visible_elements"][0]["text"], "[redacted]")
        self.assertTrue(state["visible_elements"][0]["redacted"])
        self.assertIsNone(state["visible_elements"][0]["confidence"])
        self.assertEqual(state["visible_elements"][0]["freshness"], "stale")

    def test_clear_live_elements_resets_element_state_and_keeps_page_text_separate(self):
        tracker = StateTracker(self.cfg)
        observed_at = utc_now()
        element = ElementObservation(
            "uia:Button:Continue", "Button", "Continue",
            [10, 20, 100, 30], "uia", observed_at,
        )
        tracker.update([element], observed_at, "TestApp", {"width": 100, "height": 100})
        tracker.set_page_text("private page text", "https://example.test", observed_at)

        tracker.clear_live_elements()

        state = tracker.get_state()
        self.assertEqual(tracker.observations, {})
        self.assertEqual(tracker.last_seen, {})
        self.assertEqual(tracker._bounds, {})
        self.assertIsNone(tracker.active_application)
        self.assertIsNone(tracker.last_observation_at)
        self.assertEqual(state["visible_elements"], [])
        self.assertIsNone(state["observation_timestamp"])
        self.assertIsNone(state["active_application"])
        self.assertEqual(state["page_text"], "private page text")
        self.assertEqual(state["page_text_url"], "https://example.test")
        self.assertEqual(state["page_text_at"], observed_at)

        tracker.clear_page_text()
        state = tracker.get_state()
        self.assertIsNone(state["page_text"])
        self.assertIsNone(state["page_text_url"])
        self.assertIsNone(state["page_text_at"])

    def test_event_condition_matching(self):
        bus = EventBus(4)
        cid = bus.subscribe({"type": "element_appeared", "text": "Continue"})
        bus.publish([{"id": 1, "type": "element_appeared", "name": "Continue"}])
        bus.publish([{"id": 2, "type": "element_disappeared", "name": "Continue"}])
        self.assertIsNotNone(bus.next_event(cid, timeout=0.2))
        self.assertIsNone(bus.next_event(cid, timeout=0.2))
        self.assertTrue(matches({}, {"type": "anything"}))

    def test_bounded_retention(self):
        self.cfg.max_observations = 2
        self.cfg.max_events = 2
        self.cfg.max_element_rows = 2
        memory = MemoryStore(self.cfg)
        now = utc_now()
        element = ElementObservation("k", "Button", "Go", [1, 2, 3, 4], "uia", now)
        for i in range(4):
            memory.record(now, now, True, [1, 2, 3, 4], "App",
                          {"width": 10, "height": 10}, [element],
                          [{"type": "element_appeared", "timestamp": now, "name": "Go"}])
        stats = memory.stats()
        self.assertLessEqual(stats["rows"]["observations"], 2)
        self.assertLessEqual(stats["rows"]["events"], 2)
        self.assertLessEqual(stats["rows"]["elements"], 2)
        self.assertGreater(stats["pruned_rows"], 0)

    def test_perception_cache_ttl_and_invalidation(self):
        self.assertGreaterEqual(ObserverConfig().perception_cache_ttl_s, 10.0)
        perception = UIAPerception(cache_ttl_s=12.0)
        perception._cache["stale"] = (time.monotonic(), [])
        perception._root_cache = (time.monotonic(), object())
        perception.invalidate()
        self.assertEqual(perception._cache, {})
        self.assertIsNone(perception._root_cache)

    def test_region_scan_uses_warm_cache(self):
        # A warm cache must satisfy region-filtered perception without a new
        # UIA scan; otherwise the capture loop scans on every changed frame.
        fake = types.ModuleType("uiautomation")
        fake.GetRootControl = lambda: (_ for _ in ()).throw(
            AssertionError("UIA scan must not run on a warm cache")
        )
        previous = sys.modules.get("uiautomation")
        sys.modules["uiautomation"] = fake
        try:
            perception = UIAPerception(cache_ttl_s=12.0)
            root = types.SimpleNamespace(Name="Test")
            element = ElementObservation(
                "uia:Button:Continue", "Button", "Continue", [10, 20, 100, 40],
                "uia", utc_now(),
            )
            perception._root_cache = (time.monotonic(), root)
            perception._cache[perception._window_id(root, 0)] = (time.monotonic(), [element])
            found = perception.perceive([0, 0, 50, 50])
            self.assertEqual(found, [element])
            self.assertEqual(perception.perceive([900, 900, 10, 10]), [])
        finally:
            if previous is None:
                sys.modules.pop("uiautomation", None)
            else:
                sys.modules["uiautomation"] = previous

    def test_pixel_change_detection_does_not_block_on_uia_scan(self):
        cfg = ObserverConfig(
            data_dir=Path(self.tmp.name), api_enabled=False, visible_indicator=False
        )
        observer = VisualObserver(cfg)
        observer.consent.grant()
        scans = []
        observer.perception.invalidate = lambda: scans.append("invalidate")
        observer.perception.perceive_all = lambda _region=None: scans.append("scan") or []
        observer.capture.foreground_app = lambda: "App A"
        first = Image.new("RGB", (80, 60), (0, 0, 0))
        observer._on_frame(Frame(first, utc_now()))
        observer.capture.foreground_app = lambda: "App B"
        second = Image.new("RGB", (80, 60), (0, 0, 0))
        second.paste((255, 255, 255), (0, 0, 40, 30))
        observer._on_frame(Frame(second, utc_now()))
        self.assertEqual(scans, [])

    def test_plan_action_uses_observed_source_and_coordinates(self):
        cfg = ObserverConfig(
            data_dir=Path(self.tmp.name), api_enabled=False, visible_indicator=False
        )
        observer = VisualObserver(cfg)
        observer.consent.grant()
        observer.capture.foreground_app = lambda: "Test App"
        now = utc_now()
        elements = [
            ElementObservation("uia:Button:Continue", "Button", "Continue",
                               [10, 20, 100, 40], "uia", now),
            ElementObservation("e7", "Button", "Submit", [200, 300, 80, 30],
                               "agent_browser_dom", now),
            ElementObservation("uia:Edit:pw", "Edit", "[password field]",
                               [5, 5, 50, 20], "uia", now, redacted=True),
        ]
        observer.state.update(elements, now, "App", {"width": 1920, "height": 1080})

        desktop = observer.operation("plan_action", goal="click Continue")
        self.assertTrue(desktop["ok"])
        self.assertEqual(desktop["plan"]["tool"], "browser_click")
        self.assertEqual(desktop["plan"]["args"], {"x": 60, "y": 40})
        self.assertEqual(desktop["plan"]["verified_region"], [10, 20, 100, 40])
        self.assertEqual(desktop["plan"]["target"]["freshness"], "fresh")

        dom = observer.operation("plan_action", goal="Submit")
        self.assertEqual(dom["plan"]["tool"], "browser_click_id")
        self.assertEqual(dom["plan"]["args"], {"id": "e7"})

        self.assertFalse(observer.operation("plan_action", goal="nonexistent")["ok"])
        self.assertFalse(observer.operation("plan_action", goal="password")["ok"])
        self.assertFalse(observer.operation("plan_action", goal="")["ok"])

    def test_plan_action_never_plans_redacted_uia_password_field(self):
        cfg = ObserverConfig(
            data_dir=Path(self.tmp.name), api_enabled=False, visible_indicator=False
        )
        observer = VisualObserver(cfg)
        observer.consent.grant()
        observer.capture.foreground_app = lambda: "Test App"
        now = utc_now()
        observer.state.update([
            ElementObservation(
                "uia:PasswordBox", "EditControl", "[password field]",
                [5, 5, 50, 20], "uia", now, redacted=True,
            ),
        ], now, "App", {"width": 1920, "height": 1080})

        plan = observer.operation("plan_action", goal="password")
        self.assertFalse(plan["ok"])
        self.assertNotIn("plan", plan)
        actionable = observer.operation("get_actionable_elements")
        self.assertNotIn(
            "uia:PasswordBox", [item["element_id"] for item in actionable["elements"]]
        )

    def test_plan_action_allows_non_redacted_password_button(self):
        cfg = ObserverConfig(
            data_dir=Path(self.tmp.name), api_enabled=False, visible_indicator=False
        )
        observer = VisualObserver(cfg)
        observer.consent.grant()
        observer.capture.foreground_app = lambda: "Test App"
        now = utc_now()
        observer.state.update([
            ElementObservation(
                "uia:ChangePasswordButton", "ButtonControl", "Change password",
                [100, 50, 120, 30], "uia", now,
            ),
        ], now, "App", {"width": 1920, "height": 1080})

        plan = observer.operation("plan_action", goal="password")
        self.assertTrue(plan["ok"])
        self.assertEqual(plan["plan"]["tool"], "browser_click")
        self.assertNotIn("next", plan["plan"])

    def test_memory_records_and_search(self):
        memory = MemoryStore(self.cfg)
        now = utc_now()
        element = ElementObservation(
            element_key="uia:Button:Go", element_type="Button", name="Go",
            bounds=[1, 2, 3, 4], source="uia", observed_at=now,
        )
        ids = memory.record(now, now, True, [1, 2, 3, 4], "App",
                            {"width": 100, "height": 100}, [element],
                            [{"type": "element_appeared", "timestamp": now, "name": "Go"}])
        self.assertEqual(len(ids), 1)
        self.assertEqual(len(memory.get_events()), 1)
        self.assertEqual(len(memory.search_history(None, None, "Go")), 1)
        memory.delete_visual_data(include_events=True)
        self.assertEqual(len(memory.get_events()), 0)

    def test_history_redacts_urls_while_preserving_other_uia_names(self):
        memory = MemoryStore(self.cfg)
        url = "https://private.example/path?session=marker"
        now = utc_now()
        element = ElementObservation(
            element_key=f"uia:Address:{url}",
            element_type="EditControl",
            name=f"Address field {url}",
            bounds=[0, 0, 100, 20],
            source="uia",
            observed_at=now,
        )
        events = [{
            "type": "element_appeared",
            "element_key": element.element_key,
            "name": element.name,
            "active_application": f"{url} - Browser",
            "timestamp": now,
        }]

        memory.record(
            captured_at=now,
            processed_at=now,
            changed=True,
            changed_region=None,
            active_app=f"{url} - Browser",
            screen={"width": 100, "height": 100},
            elements=[element],
            events=events,
        )

        results = memory.search_history(None, None, "Address")
        serialized = repr((results, memory.get_events()))
        self.assertEqual(results[0]["name"], "Address field [URL]")
        self.assertEqual(results[0]["element_key"], "uia:Address:[URL]")
        self.assertNotIn(url, serialized)
        self.assertNotIn("session=marker", serialized)
        self.assertIn("Address field [URL]", serialized)


if __name__ == "__main__":
    unittest.main(verbosity=2)
