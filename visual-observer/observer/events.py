"""In-process event bus with bounded per-client queues for SSE."""

from __future__ import annotations

import queue
import threading
import uuid
from typing import Any


class EventBus:
    def __init__(self, queue_size: int = 256):
        self.queue_size = queue_size
        self._lock = threading.Lock()
        self._clients: dict[str, dict[str, Any]] = {}

    def subscribe(self, condition: dict[str, Any]) -> str:
        client_id = uuid.uuid4().hex
        with self._lock:
            self._clients[client_id] = {
                "condition": condition or {},
                "queue": queue.Queue(maxsize=self.queue_size),
                "last_event_id": 0,
            }
        return client_id

    def unsubscribe(self, client_id: str) -> bool:
        with self._lock:
            return self._clients.pop(client_id, None) is not None

    def set_last_event_id(self, client_id: str, event_id: int) -> None:
        with self._lock:
            if client_id in self._clients:
                self._clients[client_id]["last_event_id"] = event_id

    def publish(self, events: list[dict[str, Any]]) -> None:
        with self._lock:
            clients = list(self._clients.values())
        for event in events:
            for client in clients:
                if not matches(client["condition"], event):
                    continue
                try:
                    client["queue"].put_nowait(event)
                except queue.Full:
                    # Slow client is marked for removal; SSE handler reconnects
                    # using the last event ID.
                    with self._lock:
                        for cid, c in list(self._clients.items()):
                            if c is client:
                                self._clients.pop(cid, None)

    def next_event(self, client_id: str, timeout: float = 1.0) -> dict[str, Any] | None:
        with self._lock:
            client = self._clients.get(client_id)
        if not client:
            return None
        try:
            return client["queue"].get(timeout=timeout)
        except queue.Empty:
            return None

    def clients(self) -> int:
        with self._lock:
            return len(self._clients)


def matches(condition: dict[str, Any], event: dict[str, Any]) -> bool:
    if not condition:
        return True
    wanted_type = condition.get("type")
    if wanted_type and wanted_type != event.get("type"):
        return False
    text = condition.get("text")
    if text:
        haystack = f"{event.get('name','')} {event.get('value','')}".lower()
        if str(text).lower() not in haystack:
            return False
    element_key = condition.get("element_key")
    if element_key and element_key != event.get("element_key"):
        return False
    return True
