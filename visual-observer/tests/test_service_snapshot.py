"""Live browser-snapshot policy tests without launching a real browser."""

from __future__ import annotations

import sys
import tempfile
import unittest
import threading
import json
import urllib.request
from pathlib import Path
from unittest.mock import patch
from PIL import Image

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from observer.config import ObserverConfig
from observer.consent import utc_now
from observer.api import ObserverHTTPServer
from observer.perception import ElementObservation
from observer.service import VisualObserver


class ServiceSnapshotTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.config = ObserverConfig(
            data_dir=Path(self.tmp.name),
            api_enabled=False,
            visible_indicator=False,
            excluded_apps=["password manager"],
        )
        self.observer = VisualObserver(self.config)
        self.observer.consent.grant()
        self.observer.capture.foreground_app = lambda: "Browser"
        self.read_count = 0

        def read_snapshot():
            self.read_count += 1
            return {
                "supported": True,
                "title": "Private page",
                "url": "https://example.test/path?session=secret#fragment",
                "text": "PRIVATE BODY AND DRAFT",
                "active_tab": 0,
                "tabs": [
                    {"index": 0, "title": "Private page", "url": "https://example.test/path?session=secret", "active": True},
                    {"index": 1, "title": "Background", "url": "https://example.test/other", "active": False},
                ],
                "controls": [{
                    "id": "e1", "tag": "INPUT", "input_type": "text",
                    "label": "Private control label", "bounds": [10, 20, 100, 30],
                }, {
                    "id": "e2", "tag": "INPUT", "input_type": "password",
                    "label": "[password field]", "bounds": [10, 60, 100, 30],
                    "redacted": True,
                }],
                "safe_control_labels": True,
                "observed_at": utc_now(),
            }

        self.observer.page_text.read = read_snapshot
        self.observer.page_text.read_active_tab = lambda: {
            "ok": True,
            "index": 0,
            "url": "https://example.test/path?session=secret#fragment",
        }

    def tearDown(self):
        self.observer.stop()
        self.tmp.cleanup()

    def _seed_live_uia_control(self, name: str = "Continue"):
        observed_at = utc_now()
        element = ElementObservation(
            f"uia:1:101:Button:{name}", "Button", name,
            [10, 20, 80, 30], "uia", observed_at,
            window_id="1:101", window_title="Browser",
        )
        events = self.observer.state.update(
            [element], observed_at, "Browser", {"width": 100, "height": 100}
        )
        self.observer.memory.record(
            captured_at=observed_at, processed_at=observed_at, changed=True,
            changed_region=None, active_app="Browser",
            screen={"width": 100, "height": 100}, elements=[element], events=events,
        )
        return element

    def _assert_live_state_cleared_and_history_preserved(self, name: str = "Continue"):
        current = self.observer.operation("get_current_state")
        self.assertEqual(current["visible_elements"], [])
        self.assertNotIn(name, current["visible_text"])
        self.assertIsNone(current["browser_page"])
        self.assertIsNone(current["page_text"])
        self.assertIsNone(current["page_text_url"])
        self.assertIsNone(current["page_text_at"])
        self.assertIsNone(current["observation_timestamp"])
        self.assertIsNone(current["active_application"])

        history = self.observer.memory.search_history(None, None, name)
        self.assertTrue(history)
        self.assertEqual(history[0]["name"], name)

    def test_browser_snapshot_is_live_only_and_page_events_are_metadata_only(self):
        snapshot = self.observer._refresh_browser_snapshot()
        self.assertTrue(snapshot["supported"])
        self.assertEqual(self.read_count, 1)

        current = self.observer.operation("get_current_state")
        self.assertEqual(current["browser_page"]["text"], "PRIVATE BODY AND DRAFT")
        self.assertEqual(len(current["browser_page"]["tabs"]), 2)
        self.assertEqual(current["browser_page"]["controls"][0]["label"], "Private control label")

        events = self.observer.memory.get_events()
        serialized = repr(events)
        self.assertNotIn("PRIVATE BODY", serialized)
        self.assertNotIn("Private control label", serialized)
        self.assertNotIn("session=secret", serialized)
        self.assertNotIn("example.test", serialized)

    def test_dom_controls_plan_safely_and_never_plan_password_typing(self):
        snapshot = self.observer._refresh_browser_snapshot()
        self.assertTrue(snapshot["supported"])

        plan = self.observer.operation("plan_action", goal="click Private control label")
        self.assertTrue(plan["ok"])
        self.assertEqual(plan["plan"]["tool"], "browser_click_id")
        self.assertEqual(plan["plan"]["args"], {"id": "e1"})
        self.assertEqual(plan["plan"]["next"]["tool"], "browser_type_id")

        password_plan = self.observer.operation("plan_action", goal="password")
        self.assertFalse(password_plan["ok"])
        inputs = self.observer.operation("get_inputs")["inputs"]
        password = next(item for item in inputs if item.get("input_type") == "password")
        self.assertTrue(password["redacted"])
        self.assertNotIn("value", password)

    def test_explicit_refresh_scans_all_windows_and_reports_real_status(self):
        scans = []
        self.observer.perception.invalidate = lambda: None
        self.observer.perception.perceive_all = lambda region=None: scans.append(region) or []
        self.observer.perception.perceive = lambda *_args, **_kwargs: self.fail(
            "refresh must use multi-window perception"
        )

        state = self.observer.operation("refresh_observation")
        self.assertNotIn("error", state)
        self.assertEqual(scans, [None])
        self.assertEqual(state["observer_status"], self.observer.status.state)

        self.observer.operation("pause")
        paused = self.observer.operation("get_current_state")
        self.assertEqual(paused["observer_status"], "paused")
        self.assertIsNone(paused["browser_page"])

    def test_page_read_is_blocked_without_consent(self):
        self.observer.consent.revoke()
        result = self.observer.operation("get_page_text")
        self.assertFalse(result["supported"])
        self.assertEqual(self.read_count, 0)
        self.assertIsNone(self.observer.operation("get_current_state")["browser_page"])

    def test_permission_loss_during_page_read_clears_browser_and_uia_live_state(self):
        self.observer._refresh_browser_snapshot()
        self._seed_live_uia_control()
        successful_read = self.observer.page_text.read

        def read_and_revoke():
            self.observer.consent.revoke()
            return successful_read()

        self.observer.page_text.read = read_and_revoke
        result = self.observer._refresh_browser_snapshot()

        self.assertFalse(result["supported"])
        self.assertEqual(result["reason"], "observer is awaiting_consent")
        self.assertIn("observed_at", result)
        self.assertNotIn("timestamp", result)
        self.assertEqual(self.read_count, 2)
        self._assert_live_state_cleared_and_history_preserved()

    def test_final_post_read_recheck_clears_live_state_without_lock_reentry(self):
        self.observer._refresh_browser_snapshot()
        self._seed_live_uia_control()
        original_reason = self.observer.capture.observation_block_reason
        reason_calls = 0
        lock_checks = []

        def blocked_on_final_check():
            nonlocal reason_calls
            reason_calls += 1
            if reason_calls == 4:
                return "excluded_app"
            return original_reason()

        original_clear = self.observer._clear_live_observation_state

        def probe_clear():
            acquired = self.observer._perception_lock.acquire(blocking=False)
            lock_checks.append(("perception_free", acquired))
            if acquired:
                self.observer._perception_lock.release()
            snapshot_lock_owned = getattr(
                self.observer._browser_snapshot_lock, "_is_owned", lambda: False
            )()
            lock_checks.append(("snapshot_lock_owned", snapshot_lock_owned))
            original_clear()

        self.observer.capture.observation_block_reason = blocked_on_final_check
        self.observer._clear_live_observation_state = probe_clear
        result = self.observer._refresh_browser_snapshot()
        self.observer.capture.observation_block_reason = original_reason

        self.assertFalse(result["supported"])
        self.assertEqual(result["reason"], "observer is excluded_app")
        self.assertGreaterEqual(reason_calls, 4)
        self.assertIn(("perception_free", True), lock_checks)
        self.assertIn(("snapshot_lock_owned", False), lock_checks)
        self._assert_live_state_cleared_and_history_preserved()

    def test_pause_clears_browser_and_uia_live_state_but_preserves_history(self):
        self.observer._refresh_browser_snapshot()
        self._seed_live_uia_control()

        self.observer.operation("pause")

        self._assert_live_state_cleared_and_history_preserved()

    def test_excluded_foreground_app_clears_browser_and_uia_live_state(self):
        self.observer._refresh_browser_snapshot()
        self._seed_live_uia_control()
        self.observer.capture.foreground_app = lambda: "Password Manager"

        result = self.observer._refresh_browser_snapshot()

        self.assertFalse(result["supported"])
        self.assertEqual(result["reason"], "observer is excluded_app")
        self.assertEqual(self.read_count, 1)
        self._assert_live_state_cleared_and_history_preserved()

    def test_consent_revocation_clears_browser_and_uia_live_state(self):
        self.observer._refresh_browser_snapshot()
        self._seed_live_uia_control()
        self.observer.consent.revoke()

        result = self.observer.operation("get_page_text")

        self.assertFalse(result["supported"])
        self.assertEqual(result["reason"], "observer is awaiting_consent")
        self.assertEqual(self.read_count, 1)
        self._assert_live_state_cleared_and_history_preserved()

    def test_permission_transition_clears_uia_cache_without_waiting_for_status_poll(self):
        self.observer._refresh_browser_snapshot()
        element = self._seed_live_uia_control()
        self.observer.perception._cache["Browser"] = (0.0, [element])
        self.observer.consent.revoke()

        reason = self.observer._handle_permission_transition(None)

        self.assertEqual(reason, "awaiting_consent")
        self.assertEqual(self.observer.perception._cache, {})
        self._assert_live_state_cleared_and_history_preserved()

    def test_capture_drops_frame_and_clears_live_state_if_consent_revoked_during_grab(self):
        self.observer._refresh_browser_snapshot()
        self._seed_live_uia_control()
        captured = []
        blocked = []
        callback_lock_free = []
        self.observer.capture.set_on_frame(captured.append)
        original_blocked = self.observer.capture._on_blocked

        def on_blocked(reason):
            acquired = self.observer.capture._lock.acquire(blocking=False)
            callback_lock_free.append(acquired)
            if acquired:
                self.observer.capture._lock.release()
            blocked.append(reason)
            original_blocked(reason)

        self.observer.capture.set_on_blocked(on_blocked)

        def revoke_during_grab(*_args, **_kwargs):
            self.observer.consent.revoke()
            return Image.new("RGB", (20, 20), (12, 12, 12))

        with patch("observer.capture.ImageGrab.grab", side_effect=revoke_during_grab):
            frame = self.observer.capture.capture_once()

        self.assertIsNone(frame)
        self.assertIsNone(self.observer.capture.frame)
        self.assertEqual(captured, [])
        self.assertEqual(blocked, ["awaiting_consent"])
        self.assertEqual(callback_lock_free, [True])
        self._assert_live_state_cleared_and_history_preserved()

    def test_desktop_permission_loss_during_scan_clears_all_live_state(self):
        self.observer._refresh_browser_snapshot()
        self._seed_live_uia_control()

        def scan_and_revoke(_region=None):
            self.observer.consent.revoke()
            return []

        self.observer.perception.perceive_all = scan_and_revoke
        result = self.observer._refresh_desktop_observation()

        self.assertFalse(result)
        self._assert_live_state_cleared_and_history_preserved()

    def test_pause_and_excluded_app_clear_snapshot_and_block_reads(self):
        self.observer._refresh_browser_snapshot()
        self.observer.operation("pause")
        self.assertIsNone(self.observer.operation("get_current_state")["browser_page"])
        self.assertFalse(self.observer.operation("get_page_text")["supported"])
        self.assertEqual(self.read_count, 1)

        self.observer.operation("resume")
        self.observer.capture.foreground_app = lambda: "Password Manager"
        result = self.observer._refresh_browser_snapshot()
        self.assertFalse(result["supported"])
        self.assertEqual(self.read_count, 1)
        self.assertIsNone(self.observer.operation("get_current_state")["browser_page"])

    def test_action_verification_operations_are_blocked_without_advancing_baseline(self):
        baseline_calls = []
        self.observer.capture.region_delta = lambda *_args, **_kwargs: baseline_calls.append(True)
        original_reason = self.observer.capture.observation_block_reason

        for reason in ("paused", "awaiting_consent", "excluded_app"):
            with self.subTest(reason=reason):
                self.observer.capture.observation_block_reason = lambda r=reason: r
                mark = self.observer.operation("mark_action_baseline", region=[0, 0, 10, 10])
                verify = self.observer.operation("verify_action", region=[0, 0, 10, 10])
                self.assertTrue(mark["blocked"])
                self.assertTrue(verify["blocked"])
                self.assertEqual(mark["error"], f"observer is {reason}")
                self.assertEqual(verify["error"], f"observer is {reason}")

        self.observer.capture.observation_block_reason = original_reason
        self.assertEqual(baseline_calls, [])

    def test_page_and_desktop_cycles_survive_transient_memory_errors(self):
        original_record = self.observer.memory.record
        failure = {"next": True}

        def fail_first_record(*args, **kwargs):
            if failure["next"]:
                failure["next"] = False
                raise RuntimeError("simulated database lock")
            return original_record(*args, **kwargs)

        self.observer.memory.record = fail_first_record
        self.observer._page_cycle()
        self.observer._page_cycle()
        self.assertGreaterEqual(self.read_count, 2)

        self.observer.perception.invalidate = lambda: None
        self.observer.perception.perceive_all = lambda _region=None: []
        failure["next"] = True
        self.observer._desktop_cycle()
        self.observer._desktop_cycle()

        errors = self.observer.status.errors
        self.assertTrue(any("page observation cycle failed: RuntimeError" in error for error in errors))
        self.assertTrue(any("desktop observation cycle failed: RuntimeError" in error for error in errors))

    def test_browser_and_desktop_refreshes_are_serialized(self):
        counter_lock = threading.Lock()
        counter = {"active": 0, "maximum": 0}
        release = threading.Event()
        browser_started = threading.Event()
        desktop_started = threading.Event()
        page_calls = {"count": 0}

        def enter_refresh_body(kind):
            with counter_lock:
                counter["active"] += 1
                counter["maximum"] = max(counter["maximum"], counter["active"])
            if kind == "browser":
                browser_started.set()
                release.wait(2)
            else:
                desktop_started.set()

        def leave_refresh_body():
            with counter_lock:
                counter["active"] -= 1

        original_page_read = self.observer.page_text.read

        def browser_read():
            page_calls["count"] += 1
            enter_refresh_body("browser")
            try:
                return original_page_read()
            finally:
                leave_refresh_body()

        def desktop_scan(_region=None):
            enter_refresh_body("desktop")
            try:
                return []
            finally:
                leave_refresh_body()

        self.observer.page_text.read = browser_read
        self.observer.perception.invalidate = lambda: None
        self.observer.perception.perceive_all = desktop_scan
        errors = []
        responses = []
        server = ObserverHTTPServer(("127.0.0.1", 0), self.observer)
        server_thread = threading.Thread(target=server.serve_forever, daemon=True)
        server_thread.start()

        def post_operation(operation_name):
            payload = json.dumps({"operation": operation_name, "params": {}}).encode("utf-8")
            request = urllib.request.Request(
                f"http://127.0.0.1:{server.server_address[1]}/v1/operations",
                data=payload,
                headers={
                    "Authorization": f"Bearer {server.token}",
                    "Content-Type": "application/json",
                },
                method="POST",
            )
            with urllib.request.urlopen(request, timeout=5) as response:
                responses.append(json.loads(response.read()))

        def run(operation_name):
            try:
                post_operation(operation_name)
            except Exception as exc:
                errors.append(exc)

        browser_thread = threading.Thread(target=run, args=("get_page_text",))
        browser_thread.start()
        self.assertTrue(browser_started.wait(timeout=2))

        desktop_thread = threading.Thread(target=run, args=("get_inputs",))
        desktop_thread.start()
        try:
            self.assertFalse(desktop_started.wait(timeout=0.2))
        finally:
            release.set()
            browser_thread.join(timeout=5)
            desktop_thread.join(timeout=5)
            server.shutdown()
            server.server_close()
            server_thread.join(timeout=2)

        self.assertFalse(browser_thread.is_alive())
        self.assertFalse(desktop_thread.is_alive())
        self.assertEqual(errors, [])
        self.assertEqual(len(responses), 2)
        self.assertTrue(all(response["ok"] for response in responses))
        self.assertTrue(desktop_started.is_set())
        self.assertGreaterEqual(page_calls["count"], 2)
        self.assertEqual(counter["maximum"], 1)

    def test_pause_clears_live_uia_state_but_preserves_user_history(self):
        observed_at = utc_now()
        element = ElementObservation(
            "uia:1:101:Button:Continue", "Button", "Continue",
            [10, 20, 80, 30], "uia", observed_at,
            window_id="1:101", window_title="Browser",
        )
        events = self.observer.state.update(
            [element], observed_at, "Browser", {"width": 100, "height": 100}
        )
        self.observer.memory.record(
            captured_at=observed_at, processed_at=observed_at, changed=True,
            changed_region=None, active_app="Browser",
            screen={"width": 100, "height": 100}, elements=[element], events=events,
        )

        self.observer.operation("pause")
        current = self.observer.operation("get_current_state")
        history = self.observer.memory.search_history(None, None, "Continue")
        self.assertEqual(current["visible_elements"], [])
        self.assertEqual(history[0]["name"], "Continue")


if __name__ == "__main__":
    unittest.main(verbosity=2)
