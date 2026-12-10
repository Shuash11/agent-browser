"""Observer service orchestration.

Independent of any LLM. Pipeline: capture -> detect -> perceive -> track ->
record -> respond.
"""

from __future__ import annotations

import copy
import threading
import time
from typing import Any

from .api import ObserverHTTPServer
from .capture import CaptureService
from .change import ChangeDetector
from .config import ObserverConfig
from .consent import ConsentStore, utc_now
from .events import EventBus
from .memory import MemoryStore
from .page_text import PageTextSource
from .perception import UIAPerception
from .scoring import dedupe_actionable, goal_tokens, is_ambiguous, rank_candidates
from .state import StateTracker, parse_ts
from .status import StatusMonitor, VisibleIndicator


def _goal_tokens(goal: str) -> list[str]:
    """Content tokens for matching a goal against element labels.

    Delegates to observer.scoring (drops goal verbs/stopwords); kept as a
    module-level name for existing callers/tests.
    """
    return goal_tokens(goal)


class VisualObserver:
    def __init__(self, config: ObserverConfig | None = None):
        self.config = config or ObserverConfig.load()
        self.config.ensure_dirs()
        self.consent = ConsentStore(self.config)
        self.status = StatusMonitor(self.config)
        self.capture = CaptureService(self.config, self.consent, self.status)
        self.change = ChangeDetector(self.config)
        self.perception = UIAPerception(
            cache_ttl_s=self.config.perception_cache_ttl_s,
            excluded_apps=self.config.excluded_apps,
        )
        self.state = StateTracker(self.config)
        self.memory = MemoryStore(self.config)
        self.events = EventBus(self.config.sse_queue_size)
        self.page_text = PageTextSource(
            timeout=self.config.browser_snapshot_timeout_s,
            max_page_text_chars=self.config.max_page_text_chars,
        )
        self.indicator = VisibleIndicator() if self.config.visible_indicator else None
        self._thread: threading.Thread | None = None
        self._page_thread: threading.Thread | None = None
        self._perception_thread: threading.Thread | None = None
        self._permission_thread: threading.Thread | None = None
        self._http_thread: threading.Thread | None = None
        self.http: ObserverHTTPServer | None = None
        self._stop = threading.Event()
        self._perception_lock = threading.Lock()
        self._browser_read_lock = threading.RLock()
        self._refresh_serial_lock = threading.RLock()
        self._browser_snapshot_lock = threading.RLock()
        self._browser_snapshot: dict[str, Any] | None = None
        self._last_change = time.monotonic()
        self.capture.set_on_frame(self._on_frame)
        self.capture.set_on_blocked(self._on_capture_blocked)
        self.capture.set_fps_provider(self._adaptive_fps)

    def _adaptive_fps(self) -> float:
        idle = time.monotonic() - self._last_change
        if idle >= 5.0:
            return self.config.min_sample_fps
        return self.config.sample_fps

    def _on_capture_blocked(self, reason: str) -> None:
        """Clear all live observation state after a capture policy block."""
        self.status.set_state(reason)
        self._clear_live_observation_state()

    def _on_frame(self, frame) -> None:
        reason = self.capture.observation_block_reason()
        if reason:
            self.status.set_state(reason)
            self._clear_live_observation_state()
            return
        result = self.change.detect(frame.image)
        if not result.changed:
            return
        self._last_change = time.monotonic()
        app = self.capture.foreground_app()
        events: list[dict] = []
        if result.signature and result.signature != getattr(self, "_last_region_signature", None):
            self._last_region_signature = result.signature
            events.append({
                "type": "visual_region_changed",
                "region": result.region,
                "signature": result.signature,
                "changed_ratio": result.changed_ratio,
                "timestamp": result.detected_at,
            })
        screen = {"width": frame.image.width, "height": frame.image.height}
        if events:
            reason = self.capture.observation_block_reason()
            if reason:
                self.status.set_state(reason)
                self._clear_live_observation_state()
                return
            event_ids = self.memory.record(
                captured_at=frame.captured_at,
                processed_at=utc_now(),
                changed=True,
                changed_region=result.region,
                active_app=app,
                screen=screen,
                elements=[],
                events=events,
            )
            for event_id, event in zip(event_ids, events):
                event["id"] = event_id
            self.events.publish(events)
        self.status.note_observation()

    def _clear_browser_snapshot(self) -> None:
        with self._browser_snapshot_lock:
            self._browser_snapshot = None
            self.state.clear_page_text()

    def _clear_live_observation_state(self) -> None:
        """Clear live desktop/browser state while preserving SQLite history."""
        # Keep the lock order perception -> browser snapshot. Do not call this
        # method while holding the perception or browser-snapshot lock.
        with self._perception_lock:
            self.perception.invalidate()
            self._clear_browser_snapshot()
            self.state.clear_live_elements()

    @staticmethod
    def _blocked_page_snapshot(reason: str) -> dict[str, Any]:
        """Return the canonical page-source payload for a blocked read."""
        return {
            "supported": False,
            "reason": f"observer is {reason}",
            "observed_at": utc_now(),
        }

    def _browser_snapshot_for_state(self) -> dict[str, Any] | None:
        """Return the cached active-tab snapshot after identity revalidation."""
        return self._validated_browser_snapshot()

    def _validated_browser_snapshot(
        self, just_read: dict[str, Any] | None = None
    ) -> dict[str, Any] | None:
        """Validate cached browser content against the currently active tab.

        A snapshot read in this call was guarded by Agent Browser's active-tab
        read and can be returned directly. Cached content is served only after
        metadata confirms the same active tab index and URL.
        """
        with self._refresh_serial_lock:
            reason = self.capture.observation_block_reason()
            if reason:
                self.status.set_state(reason)
                self._clear_live_observation_state()
                return None
            if just_read is not None:
                if not just_read.get("supported"):
                    return None
                snapshot = copy.deepcopy(just_read)
            else:
                with self._browser_snapshot_lock:
                    snapshot = copy.deepcopy(self._browser_snapshot)
                if snapshot is None:
                    return None

                active = self.page_text.read_active_tab()
                reason = self.capture.observation_block_reason()
                if reason:
                    self.status.set_state(reason)
                    self._clear_live_observation_state()
                    return None
                if (
                    not active.get("ok")
                    or active.get("index") != snapshot.get("active_tab")
                    or active.get("url") != snapshot.get("url")
                ):
                    # A tab change invalidates only browser content. Desktop
                    # UIA state remains valid for the visible desktop.
                    self._clear_browser_snapshot()
                    return None

            observed_at = str(snapshot.get("observed_at") or "")
            age_ms = max(0.0, (time.time() - parse_ts(observed_at)) * 1000.0)
            snapshot["age_ms"] = int(age_ms)
            snapshot["freshness"] = (
                "fresh" if age_ms <= self.config.fresh_window_ms else "stale"
            )
            return snapshot

    def _current_state_payload(
        self, just_read: dict[str, Any] | None = None
    ) -> dict[str, Any]:
        with self._refresh_serial_lock:
            reason = self.capture.observation_block_reason()
            if reason:
                self.status.set_state(reason)
                self._clear_live_observation_state()
            state = self.state.get_state()
            page = self._validated_browser_snapshot(just_read) if not reason else None
            reason = self.capture.observation_block_reason()
            if reason:
                self.status.set_state(reason)
                self._clear_live_observation_state()
                state = self.state.get_state()
                page = None
            state["observer_status"] = self.status.state
            state["browser_page"] = page
            state["desktop_perception"] = {
                "complete": self.perception.last_scan_complete,
                "error": self.perception.last_scan_error,
                "nodes_visited": self.perception.last_scan_nodes,
                "windows_scanned": self.perception.last_scan_windows,
                "windows_visible": self.perception.last_scan_window_count,
            }
            return state

    def _refresh_desktop_observation(self) -> bool:
        with self._refresh_serial_lock:
            reason = self.capture.observation_block_reason()
            if reason:
                self.status.set_state(reason)
                self._clear_live_observation_state()
                return False

            blocked_reason: str | None = None
            with self._perception_lock:
                reason = self.capture.observation_block_reason()
                if reason:
                    blocked_reason = reason
                else:
                    self.perception.invalidate()
                    elements = self.perception.perceive_all(None)
                    observed_at = utc_now()
                    app = self.capture.foreground_app()
                    reason = self.capture.observation_block_reason()
                    if reason:
                        blocked_reason = reason
                    else:
                        screen = {"width": 0, "height": 0}
                        frame = self.capture.frame
                        if frame is not None:
                            screen = {"width": frame.image.width, "height": frame.image.height}
                        events = self.state.update(elements, observed_at, app, screen)
                        if events:
                            ids = self.memory.record(
                                captured_at=observed_at,
                                processed_at=observed_at,
                                changed=False,
                                changed_region=None,
                                active_app=app,
                                screen=screen,
                                elements=elements,
                                events=events,
                            )
                            for event_id, event in zip(ids, events):
                                event["id"] = event_id
                            self.events.publish(events)
                        self.status.note_observation()

            if blocked_reason:
                self.status.set_state(blocked_reason)
                # The perception lock is released before the common clear path
                # acquires perception -> browser snapshot.
                self._clear_live_observation_state()
                return False
            return True

    def _refresh_browser_snapshot(self) -> dict[str, Any]:
        with self._refresh_serial_lock:
            reason = self.capture.observation_block_reason()
            if reason:
                self.status.set_state(reason)
                self._clear_live_observation_state()
                return self._blocked_page_snapshot(reason)
            with self._browser_read_lock:
                return self._refresh_browser_snapshot_locked()

    def _refresh_browser_snapshot_locked(self) -> dict[str, Any]:
        reason = self.capture.observation_block_reason()
        if reason:
            self.status.set_state(reason)
            self._clear_live_observation_state()
            return self._blocked_page_snapshot(reason)
        page = self.page_text.read()
        reason = self.capture.observation_block_reason()
        if reason:
            self.status.set_state(reason)
            self._clear_live_observation_state()
            return self._blocked_page_snapshot(reason)
        if not page.get("supported"):
            self._clear_browser_snapshot()
            return page

        observed_at = str(page.get("observed_at") or utc_now())
        snapshot = {
            "supported": True,
            "title": page.get("title"),
            "url": page.get("url"),
            "text": str(page.get("text") or ""),
            "active_tab": page.get("active_tab"),
            "tabs": page.get("tabs") or [],
            "controls": page.get("controls") or [],
            "controls_truncated": bool(page.get("controls_truncated")),
            "text_truncated": bool(page.get("text_truncated")),
            "safe_control_labels": bool(page.get("safe_control_labels")),
            "observed_at": observed_at,
            "source": page.get("source", self.page_text.name),
        }
        previous: dict[str, Any] | None = None
        blocked_reason: str | None = None
        with self._browser_snapshot_lock:
            reason = self.capture.observation_block_reason()
            if reason:
                blocked_reason = reason
            else:
                previous = copy.deepcopy(self._browser_snapshot)
                self._browser_snapshot = snapshot
                self.state.set_page_text(
                    snapshot["text"], snapshot.get("url"), snapshot["observed_at"]
                )
        if blocked_reason:
            self.status.set_state(blocked_reason)
            # The browser snapshot lock is released before the common clear
            # path to preserve the perception -> browser snapshot order.
            self._clear_live_observation_state()
            return self._blocked_page_snapshot(blocked_reason)

        timestamp = snapshot["observed_at"]
        events: list[dict] = []
        if previous is None or previous.get("text") != snapshot["text"]:
            events.append({
                "type": "page_text_changed",
                "length": len(snapshot["text"]),
                "timestamp": timestamp,
            })
        if previous is None or previous.get("tabs") != snapshot["tabs"] or \
                previous.get("active_tab") != snapshot["active_tab"]:
            events.append({
                "type": "browser_tabs_changed",
                "tab_count": len(snapshot["tabs"]),
                "active_tab": snapshot["active_tab"],
                "timestamp": timestamp,
            })
        if previous is None or previous.get("controls") != snapshot["controls"]:
            events.append({
                "type": "browser_controls_changed",
                "control_count": len(snapshot["controls"]),
                "timestamp": timestamp,
            })
        if events:
            frame = self.capture.frame
            screen = (
                {"width": frame.image.width, "height": frame.image.height}
                if frame is not None else {"width": 0, "height": 0}
            )
            app = self.capture.foreground_app()
            ids = self.memory.record(
                captured_at=timestamp,
                processed_at=utc_now(),
                changed=False,
                changed_region=None,
                active_app=app,
                screen=screen,
                elements=[],
                events=events,
            )
            for event_id, event in zip(ids, events):
                event["id"] = event_id
            self.events.publish(events)
        self.status.note_observation()
        return snapshot

    def _page_cycle(self) -> None:
        """Run one page observation cycle without killing the worker loop."""
        try:
            self._refresh_browser_snapshot()
        except Exception as exc:
            self.status.note_error(f"page observation cycle failed: {type(exc).__name__}")

    def _desktop_cycle(self) -> None:
        """Run one desktop observation cycle without killing the worker loop."""
        try:
            self._refresh_desktop_observation()
        except Exception as exc:
            self.status.note_error(f"desktop observation cycle failed: {type(exc).__name__}")

    def _page_observation_loop(self) -> None:
        interval = self.config.browser_snapshot_interval_s
        while not self._stop.is_set():
            self._page_cycle()
            self._stop.wait(interval)

    def _desktop_observation_loop(self) -> None:
        interval = self.config.desktop_perception_interval_s
        while not self._stop.is_set():
            self._desktop_cycle()
            self._stop.wait(interval)

    def _handle_permission_transition(self, previous_reason: str | None) -> str | None:
        """Clear live state once when monitoring becomes blocked."""
        reason = self.capture.observation_block_reason()
        if reason == previous_reason:
            return previous_reason
        if reason:
            self.status.set_state(reason)
            self._clear_live_observation_state()
        elif self.capture.consent.is_active() and not self.capture.paused:
            self.status.set_state("monitoring")
        return reason

    def _permission_transition_loop(self) -> None:
        previous_reason = self.capture.observation_block_reason()
        while not self._stop.wait(0.1):
            previous_reason = self._handle_permission_transition(previous_reason)

    def start(self) -> None:
        if self._thread:
            return
        self._stop.clear()
        if self.indicator:
            self.indicator.start()
            self.indicator.set_text(
                "VISUAL OBSERVER: MONITORING"
                if self.consent.is_active()
                else "VISUAL OBSERVER: AWAITING CONSENT"
            )
        self.capture.start()
        if self.config.capture_page_text_on_change:
            self._page_thread = threading.Thread(
                target=self._page_observation_loop,
                daemon=True,
                name="observer-page-perception",
            )
            self._page_thread.start()
        self._perception_thread = threading.Thread(
            target=self._desktop_observation_loop,
            daemon=True,
            name="observer-desktop-perception",
        )
        self._perception_thread.start()
        self._permission_thread = threading.Thread(
            target=self._permission_transition_loop,
            daemon=True,
            name="observer-permission-monitor",
        )
        self._permission_thread.start()
        if self.config.api_enabled and self.http is None:
            try:
                self.http = ObserverHTTPServer(("127.0.0.1", self.config.api_port), self)
                self._http_thread = threading.Thread(
                    target=self.http.serve_forever, daemon=True, name="observer-api"
                )
                self._http_thread.start()
            except OSError as exc:
                self.status.note_error(f"API bind failed: {exc}")

        def status_loop() -> None:
            while not self._stop.wait(1.0):
                consent = self.consent.status()
                reason = self.capture.observation_block_reason()
                if reason:
                    self.status.set_state(reason)
                self.status.queue_depth = self.events.clients()
                self.status.write_snapshot(consent)
                if self.indicator:
                    self.indicator.set_text("VISUAL OBSERVER: " + self.status.state.upper())

        self._thread = threading.Thread(target=status_loop, daemon=True, name="observer-status")
        self._thread.start()

    def stop(self) -> None:
        self._stop.set()
        self.capture.stop()
        if self.http:
            self.http.shutdown()
            self.http.server_close()
            self.http = None
        if self._http_thread:
            self._http_thread.join(timeout=2)
            self._http_thread = None
        if self._thread:
            self._thread.join(timeout=2)
            self._thread = None
        for thread_name in ("_page_thread", "_perception_thread", "_permission_thread"):
            thread = getattr(self, thread_name)
            if thread:
                thread.join(timeout=self.config.browser_snapshot_timeout_s + 2.0)
                setattr(self, thread_name, None)
        self._clear_live_observation_state()
        self.status.write_snapshot(self.consent.status())
        if self.indicator:
            self.indicator.stop()

    def operation(self, name: str, **kwargs: Any) -> dict:
        """Local dispatcher used by the HTTP API and CLI."""
        if name == "get_observer_status":
            result = self.status.snapshot(self.consent.status())
            result["storage"] = self.memory.stats()
            return result
        if name == "get_consent_status":
            return self.consent.status()
        if name == "pause":
            self.capture.pause()
            self._clear_live_observation_state()
            return {"ok": True, "state": self.status.state}
        if name == "resume":
            self.capture.resume()
            return {"ok": True, "state": self.status.state}
        if name == "self_test":
            return self.capture.self_test()
        if name == "get_current_state":
            return self._current_state_payload()
        if name == "get_recent_events":
            return {
                "events": self.memory.get_events(
                    limit=int(kwargs.get("limit", 50)),
                    after=int(kwargs.get("after_event_id", 0)),
                    event_type=kwargs.get("type"),
                )
            }
        if name == "search_history":
            return {
                "results": self.memory.search_history(
                    start=kwargs.get("start"),
                    end=kwargs.get("end"),
                    text=kwargs.get("text"),
                    limit=int(kwargs.get("limit", 50)),
                )
            }
        if name == "plan_action":
            return self._plan_action(str(kwargs.get("goal", "")), kwargs.get("kind"))
        if name == "refresh_observation":
            return self.refresh_observation()
        if name == "get_element_location":
            with self._refresh_serial_lock:
                reason = self.capture.observation_block_reason()
                if reason:
                    self.status.set_state(reason)
                    self._clear_live_observation_state()
                    return {"matches": [], "timestamp": utc_now(), "stale": True}
                query = kwargs.get("element_id") or kwargs.get("text") or ""
                found = self.state.find(query)
                page = self._browser_snapshot_for_state()
                if page and page.get("freshness", "fresh") == "fresh":
                    needle = str(query).lower()
                    found.extend(
                        self._actionable_browser_control(control, page["observed_at"])
                        for control in page.get("controls", [])
                        if needle and (
                            needle in str(control.get("label", "")).lower()
                            or needle == str(control.get("id", "")).lower()
                        )
                    )
                reason = self.capture.observation_block_reason()
                if reason:
                    self.status.set_state(reason)
                    self._clear_live_observation_state()
                    return {"matches": [], "timestamp": utc_now(), "stale": True}
                return {"matches": found, "timestamp": utc_now()}
        if name == "get_visual_snapshot":
            return {
                "ok": False,
                "error": "snapshot retention disabled by configuration",
                "timestamp": utc_now(),
            }
        if name == "subscribe_event":
            condition = kwargs.get("condition") or {}
            client_id = self.events.subscribe(condition)
            return {"subscription_id": client_id, "sse_path": f"/v1/events?subscription_id={client_id}"}
        if name == "unsubscribe_event":
            ok = self.events.unsubscribe(str(kwargs.get("subscription_id", "")))
            return {"ok": ok}
        if name == "get_visual_regions":
            return {
                "regions": self.memory.get_events(
                    limit=int(kwargs.get("limit", 20)), event_type="visual_region_changed",
                ),
                "timestamp": utc_now(),
            }
        if name == "get_page_text":
            page = self._refresh_browser_snapshot()
            reason = self.capture.observation_block_reason()
            if reason:
                self.status.set_state(reason)
                self._clear_live_observation_state()
                return self._blocked_page_snapshot(reason)
            return page
        if name == "get_inputs":
            reason = self.capture.observation_block_reason()
            if reason:
                self.status.set_state(reason)
                self._clear_live_observation_state()
                return {"inputs": [], "timestamp": utc_now(), "observer_status": self.status.state}
            with self._refresh_serial_lock:
                reason = self.capture.observation_block_reason()
                if reason:
                    self.status.set_state(reason)
                    self._clear_live_observation_state()
                    return {"inputs": [], "timestamp": utc_now(), "observer_status": self.status.state}
                self._refresh_desktop_observation()
                page_snapshot = self._refresh_browser_snapshot()
            inputs = []
            for element in self.state.get_state()["visible_elements"]:
                kind = element["type"]
                if "Edit" not in kind and "Combo" not in kind:
                    continue
                inputs.append({
                    "element_id": element["element_id"],
                    "name": element["text"],
                    "type": kind,
                    "bounds": element["bounds"],
                    "x": element["bounds"][0] + element["bounds"][2] // 2,
                    "y": element["bounds"][1] + element["bounds"][3] // 2,
                    "freshness": element["freshness"],
                    "observed_at": element["observed_at"],
                    "redacted": element["text"] == "[redacted]",
                })
            page = self._validated_browser_snapshot(page_snapshot)
            if page and page.get("freshness", "fresh") == "fresh":
                for control in page.get("controls", []):
                    tag = str(control.get("tag", "")).lower()
                    role = str(control.get("role", "")).lower()
                    input_type = str(control.get("input_type", "")).lower()
                    if tag not in {"input", "textarea", "select"} and role != "textbox":
                        continue
                    inputs.append(self._input_from_browser_control(control, page["observed_at"]))
            reason = self.capture.observation_block_reason()
            if reason:
                self.status.set_state(reason)
                self._clear_live_observation_state()
                return {"inputs": [], "timestamp": utc_now(), "observer_status": self.status.state}
            return {"inputs": inputs, "timestamp": utc_now()}
        if name == "get_actionable_elements":
            reason = self.capture.observation_block_reason()
            if reason:
                self.status.set_state(reason)
                self._clear_live_observation_state()
                return {
                    "elements": [], "scope": "desktop_uia_and_active_browser_dom",
                    "timestamp": utc_now(), "observer_status": self.status.state,
                }
            with self._refresh_serial_lock:
                reason = self.capture.observation_block_reason()
                if reason:
                    self.status.set_state(reason)
                    self._clear_live_observation_state()
                    return {
                        "elements": [], "scope": "desktop_uia_and_active_browser_dom",
                        "timestamp": utc_now(), "observer_status": self.status.state,
                    }
                self._refresh_desktop_observation()
                page_snapshot = self._refresh_browser_snapshot()
            items = []
            for element in self.state.get_state()["visible_elements"]:
                if element["freshness"] != "fresh" or element.get("redacted"):
                    continue
                x, y, w, h = element["bounds"]
                items.append({
                    "element_id": element["element_id"],
                    "text": element["text"],
                    "source": element["source"],
                    "bounds": element["bounds"],
                    "x": x + w // 2,
                    "y": y + h // 2,
                    "observed_at": element["observed_at"],
                    "suggested_tool": (
                        "browser_click_id" if element["source"] == "agent_browser_dom"
                        else "browser_click"
                    ),
                })
            page = self._validated_browser_snapshot(page_snapshot)
            if page and page.get("freshness", "fresh") == "fresh":
                items.extend(
                    self._actionable_browser_control(control, page["observed_at"])
                    for control in page.get("controls", [])
                    if str(control.get("input_type", "")).lower() != "password"
                )
            items, duplicates_removed = dedupe_actionable(items)
            reason = self.capture.observation_block_reason()
            if reason:
                self.status.set_state(reason)
                self._clear_live_observation_state()
                return {
                    "elements": [], "scope": "desktop_uia_and_active_browser_dom",
                    "timestamp": utc_now(), "observer_status": self.status.state,
                }
            return {
                "elements": items,
                "duplicates_removed": duplicates_removed,
                "controls_truncated": bool(page.get("controls_truncated")) if page else False,
                "scope": "desktop_uia_and_active_browser_dom",
                "hint": "DOM controls use browser_click_id/browser_type_id; UIA controls use screen coordinates.",
                "timestamp": utc_now(),
            }
        if name == "wait_for_event":
            condition = kwargs.get("condition") or {}
            timeout = min(30000, max(100, int(kwargs.get("timeout_ms", 5000))))
            client_id = self.events.subscribe(condition)
            deadline = time.monotonic() + timeout / 1000.0
            found = None
            try:
                while time.monotonic() < deadline:
                    found = self.events.next_event(client_id, timeout=0.2)
                    if found:
                        break
            finally:
                self.events.unsubscribe(client_id)
            return {"event": found, "timed_out": found is None, "timestamp": utc_now()}
        if name == "mark_action_baseline":
            reason = self.capture.observation_block_reason()
            if reason:
                self.status.set_state(reason)
                self._clear_live_observation_state()
                return {
                    "ok": False,
                    "error": f"observer is {reason}",
                    "blocked": True,
                    "timestamp": utc_now(),
                }
            region = kwargs.get("region")
            self.capture.region_delta(region)  # store current frame as baseline
            reason = self.capture.observation_block_reason()
            if reason:
                self.status.set_state(reason)
                self._clear_live_observation_state()
                return {
                    "ok": False,
                    "error": f"observer is {reason}",
                    "blocked": True,
                    "timestamp": utc_now(),
                }
            return {"ok": True, "baseline_at": utc_now()}
        if name == "verify_action":
            reason = self.capture.observation_block_reason()
            if reason:
                self.status.set_state(reason)
                self._clear_live_observation_state()
                return {
                    "ok": False,
                    "error": f"observer is {reason}",
                    "blocked": True,
                    "timestamp": utc_now(),
                }
            timeout = min(30000, max(100, int(kwargs.get("timeout_ms", 5000))))
            region = kwargs.get("region")
            before_capture = self.capture.frame
            deadline = time.monotonic() + timeout / 1000.0
            changed = False
            while time.monotonic() < deadline:
                reason = self.capture.observation_block_reason()
                if reason:
                    self.status.set_state(reason)
                    self._clear_live_observation_state()
                    return {
                        "ok": False,
                        "error": f"observer is {reason}",
                        "blocked": True,
                        "timestamp": utc_now(),
                    }
                current = self.capture.frame
                if current and before_capture and current.captured_at > before_capture.captured_at:
                    changed = True
                    break
                time.sleep(0.1)
            result = self.capture.region_delta(region) if changed else {
                "available": False, "reason": "no new frame after action",
            }
            return {
                "changed": changed,
                "region_diff": result,
                "observation_timestamp": self.status.last_observation_at,
                "timestamp": utc_now(),
            }
        if name == "delete_visual_data":
            return self.memory.delete_visual_data(bool(kwargs.get("include_events", False)))
        return {"ok": False, "error": f"unknown operation: {name}"}

    @staticmethod
    def _actionable_browser_control(control: dict, observed_at: str) -> dict:
        bounds = control.get("bounds") or [0, 0, 0, 0]
        x, y, w, h = [int(value) for value in bounds]
        return {
            "element_id": control.get("id", ""),
            "text": control.get("label") or "",
            "type": control.get("role") or control.get("tag") or "",
            "tag": control.get("tag", ""),
            "role": control.get("role", ""),
            "source": "agent_browser_dom",
            "bounds": [x, y, w, h],
            "x": x + w // 2,
            "y": y + h // 2,
            "observed_at": observed_at,
            "freshness": "fresh",
            "input_type": control.get("input_type", ""),
            "redacted": bool(control.get("redacted")),
            "coordinate_space": control.get("coordinate_space", "screen"),
            "suggested_tool": "browser_click_id",
        }

    @classmethod
    def _input_from_browser_control(cls, control: dict, observed_at: str) -> dict:
        item = cls._actionable_browser_control(control, observed_at)
        item["name"] = item["text"]
        item["type"] = item["input_type"] or item["type"]
        item["redacted"] = bool(control.get("redacted"))
        item.pop("suggested_tool", None)
        return item

    def _plan_action(self, goal: str, kind: str | None = None) -> dict:
        """Return one verified, ready-to-execute action plan; never acts.

        The observer only supplies evidence. Elements must be `fresh`, and
        the suggested tool follows the element source: harness DOM elements
        use `browser_click_id`, desktop (UIA) elements use `browser_click`
        with the observed screen coordinates. Credentials are never planned.
        """
        if not goal.strip():
            return {"ok": False, "error": "goal is required"}
        reason = self.capture.observation_block_reason()
        if reason:
            self.status.set_state(reason)
            self._clear_live_observation_state()
            return {
                "ok": False,
                "error": "observer is not permitted to read or plan actions",
                "goal": goal,
                "actionable": False,
                "timestamp": utc_now(),
            }
        with self._refresh_serial_lock:
            reason = self.capture.observation_block_reason()
            if reason:
                self.status.set_state(reason)
                self._clear_live_observation_state()
                return {
                    "ok": False,
                    "error": f"observer is {reason}",
                    "goal": goal,
                    "actionable": False,
                    "timestamp": utc_now(),
                }
            page = self._validated_browser_snapshot()
            tokens = _goal_tokens(goal)
            state = self.state.get_state()
            candidates = [
                e for e in state["visible_elements"]
                if e["freshness"] == "fresh" and not e.get("redacted")
            ]
            if page and page.get("freshness", "fresh") == "fresh" and page.get("safe_control_labels"):
                candidates.extend(
                    self._actionable_browser_control(control, page["observed_at"])
                    for control in page.get("controls", [])
                    if not control.get("redacted")
                    and str(control.get("input_type", "")).lower() != "password"
                    and control.get("id")
                )
            if kind:
                wanted = str(kind).lower()
                candidates = [
                    e for e in candidates
                    if wanted in e["type"].lower() or wanted in e["text"].lower()
                ]
            ranked: list[tuple[float, dict]] = []
            if tokens:
                ranked = rank_candidates(tokens, candidates)
                candidates = [element for _, element in ranked]
            if not candidates:
                return {
                    "ok": False,
                    "error": "no fresh element matched the goal",
                    "goal": goal,
                    "actionable": False,
                    "timestamp": utc_now(),
                }

            def is_input(element: dict) -> bool:
                if element.get("redacted"):
                    return False
                if element.get("source") == "uia":
                    return "Edit" in element["type"] or "Combo" in element["type"]
                return (
                    element.get("source") == "agent_browser_dom"
                    and (
                        str(element.get("tag", "")).lower() in {"input", "textarea", "select"}
                        or str(element.get("role", "")).lower() == "textbox"
                        or "textbox" in str(element["type"]).lower()
                    )
                )

            target = candidates[0]
            tool = (
                "browser_click_id" if target["source"] == "agent_browser_dom"
                else "browser_click"
            )
            x, y, w, h = target["bounds"]
            plan = {
                "tool": tool,
                "args": {"id": target["element_id"]} if tool == "browser_click_id"
                        else {"x": x + w // 2, "y": y + h // 2},
                "target": {
                    "element_id": target["element_id"],
                    "text": target["text"],
                    "source": target["source"],
                    "bounds": target["bounds"],
                    "observed_at": target["observed_at"],
                    "freshness": target["freshness"],
                },
                "verified_region": list(target["bounds"]),
                "actionable": target["freshness"] == "fresh",
                "score": ranked[0][0] if ranked else 0.0,
                "ambiguous": is_ambiguous(ranked) if ranked else False,
                "alternatives": [
                    {
                        "element_id": alt["element_id"],
                        "text": alt["text"],
                        "source": alt["source"],
                        "score": alt_score,
                    }
                    for alt_score, alt in ranked[1:3]
                ],
                "timestamp": utc_now(),
            }
            if plan["ambiguous"]:
                plan["warning"] = (
                    "multiple elements match the goal closely; "
                    "verify the target text before acting"
                )
            if is_input(target):
                plan["next"] = {
                    "tool": "browser_type_id" if tool == "browser_click_id" else "browser_type",
                    "hint": "type the desired text after focusing this input",
                }
            reason = self.capture.observation_block_reason()
            if reason:
                self.status.set_state(reason)
                self._clear_live_observation_state()
                return {
                    "ok": False,
                    "error": f"observer is {reason}",
                    "goal": goal,
                    "actionable": False,
                    "timestamp": utc_now(),
                }
            return {"ok": True, "goal": goal, "plan": plan}

    def refresh_observation(self) -> dict:
        """Force a fresh perception pass and return the resulting state.

        This refresh is consent-, pause-, and exclusion-gated. It scans all
        visible eligible windows and only the active browser tab.
        """
        reason = self.capture.observation_block_reason()
        if reason:
            self.status.set_state(reason)
            self._clear_live_observation_state()
            return {"ok": False, "error": f"observer is {reason}", "timestamp": utc_now()}
        with self._refresh_serial_lock:
            reason = self.capture.observation_block_reason()
            if reason:
                self.status.set_state(reason)
                self._clear_live_observation_state()
                return {"ok": False, "error": f"observer is {reason}", "timestamp": utc_now()}
            if not self.capture.observation_permitted():
                reason = self.capture.observation_block_reason() or "observation_blocked"
                self.status.set_state(reason)
                self._clear_live_observation_state()
                return {"ok": False, "error": f"observer is {reason}", "timestamp": utc_now()}
            self._refresh_desktop_observation()
            page_snapshot = self._refresh_browser_snapshot()
            if not self.capture.observation_permitted():
                reason = self.capture.observation_block_reason() or "observation_blocked"
                self.status.set_state(reason)
                self._clear_live_observation_state()
                return {"ok": False, "error": f"observer is {reason}", "timestamp": utc_now()}
            return self._current_state_payload(page_snapshot)
