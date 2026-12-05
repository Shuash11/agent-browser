"""Environment state tracking with explicit freshness and no invented data."""

from __future__ import annotations

import threading
from datetime import datetime, timezone
from typing import Any

from .config import ObserverConfig
from .perception import ElementObservation


def utc_now() -> str:
    return datetime.now(timezone.utc).isoformat(timespec="milliseconds").replace("+00:00", "Z")


def parse_ts(value: str) -> float:
    try:
        return datetime.fromisoformat(value.replace("Z", "+00:00")).timestamp()
    except Exception:
        return 0.0


class StateTracker:
    def __init__(self, config: ObserverConfig):
        self.config = config
        self._lock = threading.RLock()
        self.observations: dict[str, ElementObservation] = {}
        self.last_seen: dict[str, str] = {}
        self._bounds: dict[str, list[int]] = {}
        self.active_application: str | None = None
        self.screen_resolution: dict[str, int] = {"width": 0, "height": 0}
        self.last_observation_at: str | None = None
        self.page_text: str | None = None
        self.page_text_url: str | None = None
        self.page_text_at: str | None = None
        self.capture_region: list[int] | None = None

    def _freshness(self, observed_at: str, present: bool) -> str:
        if not present:
            return "absent"
        age_ms = (datetime.now(timezone.utc).timestamp() - parse_ts(observed_at)) * 1000
        return "fresh" if age_ms <= self.config.fresh_window_ms else "stale"

    def update(
        self,
        elements: list[ElementObservation],
        observed_at: str,
        active_application: str | None,
        screen_resolution: dict[str, int],
    ) -> list[dict[str, Any]]:
        with self._lock:
            events: list[dict[str, Any]] = []
            if active_application and active_application != self.active_application:
                events.append({
                    "type": "active_window_changed",
                    "value": active_application,
                    "timestamp": observed_at,
                })
                self.active_application = active_application
            self.screen_resolution = screen_resolution
            self.last_observation_at = observed_at
            current = {e.element_key: e for e in elements}
            for key, element in current.items():
                if key not in self.observations:
                    events.append({
                        "type": "element_appeared",
                        "element_key": key,
                        "name": element.name,
                        "bounds": element.bounds,
                        "timestamp": observed_at,
                    })
                self.observations[key] = element
                self.last_seen[key] = observed_at
            for key in list(self.observations):
                if key not in current:
                    age_ms = (datetime.now(timezone.utc).timestamp()
                              - parse_ts(self.last_seen.get(key, observed_at))) * 1000
                    if age_ms > self.config.element_ttl_ms:
                        events.append({
                            "type": "element_disappeared",
                            "element_key": key,
                            "name": self.observations[key].name,
                            "timestamp": observed_at,
                        })
                        del self.observations[key]
                        del self.last_seen[key]
                else:
                    old = current[key]
                    previous = getattr(self, "_bounds", {}).get(key)
                    if previous and previous != old.bounds:
                        events.append({
                            "type": "element_moved",
                            "element_key": key,
                            "from": previous,
                            "to": old.bounds,
                            "timestamp": observed_at,
                        })
            self._bounds = {k: v.bounds for k, v in self.observations.items()}
            return events

    def set_page_text(self, text: str, url: str | None, observed_at: str | None) -> None:
        with self._lock:
            self.page_text = text
            self.page_text_url = url
            self.page_text_at = observed_at

    def clear_page_text(self) -> None:
        """Remove the active browser page snapshot from live state."""
        with self._lock:
            self.page_text = None
            self.page_text_url = None
            self.page_text_at = None

    def clear_live_elements(self) -> None:
        """Clear current desktop UIA controls without deleting SQLite history."""
        with self._lock:
            self.observations.clear()
            self.last_seen.clear()
            self._bounds = {}
            self.active_application = None
            self.last_observation_at = None

    def get_state(self) -> dict[str, Any]:
        with self._lock:
            items = []
            for key, element in self.observations.items():
                present = key in self.last_seen and self.last_seen[key] == self.last_observation_at
                items.append({
                    "element_id": key,
                    "type": element.element_type,
                    "text": "[redacted]" if element.redacted else element.name,
                    "bounds": element.bounds,
                    "source": element.source,
                    "redacted": element.redacted,
                    "window_id": element.window_id,
                    "window_title": element.window_title,
                    "observed_at": element.observed_at,
                    "freshness": self._freshness(element.observed_at, present),
                    "confidence": element.confidence,
                })
            items.sort(key=lambda e: (e["freshness"] != "fresh", e["element_id"]))
            return {
                "page_text": self.page_text,
                "page_text_url": self.page_text_url,
                "page_text_at": self.page_text_at,
                "observation_timestamp": self.last_observation_at,
                "active_application": self.active_application,
                "screen_resolution": self.screen_resolution,
                "capture_region": self.capture_region,
                "visible_elements": items,
                "visible_text": [
                    e["text"] for e in items if e["text"] and e["text"] != "[redacted]"
                ],
                "stale_element_count": sum(1 for e in items if e["freshness"] != "fresh"),
                "observer_status": "monitoring",
            }

    def find(self, query: str) -> list[dict[str, Any]]:
        state = self.get_state()
        q = query.lower()
        return [
            e for e in state["visible_elements"]
            if q in e["text"].lower() or q in e["element_id"].lower()
        ]
