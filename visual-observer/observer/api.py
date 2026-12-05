"""Authenticated localhost-only HTTP API and SSE event stream."""

from __future__ import annotations

import json
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from typing import Any
from urllib.parse import parse_qs, urlparse

from .consent import utc_now


class ObserverHTTPServer(ThreadingHTTPServer):
    daemon_threads = True
    allow_reuse_address = True

    def __init__(self, address, observer):
        super().__init__(address, ObserverHandler)
        self.observer = observer
        self.token = observer.consent.api_token()


class ObserverHandler(BaseHTTPRequestHandler):
    server_version = "VisualObserver/0.1"
    protocol_version = "HTTP/1.1"

    def log_message(self, fmt: str, *args: Any) -> None:
        return

    def _authorized(self) -> bool:
        header = self.headers.get("Authorization", "")
        path = urlparse(self.path)
        token = ""
        if path.path == "/v1/events":
            token = parse_qs(path.query).get("token", [""])[0]
        else:
            token = header[7:] if header.startswith("Bearer ") else ""
        return bool(token) and token == self.server.token  # type: ignore[attr-defined]

    def _json(self, payload: dict, status: int = 200) -> None:
        body = json.dumps(payload).encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", "application/json; charset=utf-8")
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        self.wfile.write(body)

    def _error(self, code: int, message: str) -> None:
        self._json({"ok": False, "error": message, "timestamp": utc_now()}, code)

    def do_GET(self) -> None:
        path = urlparse(self.path)
        if path.path == "/v1/health":
            self._json({"ok": True, "timestamp": utc_now()})
            return
        if not self._authorized():
            self._error(401, "unauthorized")
            return
        if path.path == "/v1/events":
            self._sse(path)
            return
        self._error(404, "not found")

    def do_POST(self) -> None:
        if not self._authorized():
            self._error(401, "unauthorized")
            return
        if urlparse(self.path).path != "/v1/operations":
            self._error(404, "not found")
            return
        try:
            length = int(self.headers.get("Content-Length", "0"))
        except ValueError:
            self._error(400, "invalid content length")
            return
        if length <= 0 or length > 65536:
            self._error(400, "invalid request size")
            return
        try:
            payload = json.loads(self.rfile.read(length).decode("utf-8"))
            operation = payload.get("operation", "")
            kwargs = payload.get("params") or {}
        except (ValueError, AttributeError):
            self._error(400, "invalid JSON")
            return
        observer: Any = self.server.observer  # type: ignore[attr-defined]
        result = observer.operation(operation, **kwargs)
        response = {"ok": result.get("ok", True), "timestamp": utc_now(), "data": result}
        self._json(response)

    def _sse(self, parsed) -> None:
        observer: Any = self.server.observer  # type: ignore[attr-defined]
        params = parse_qs(parsed.query)
        subscription_id = params.get("subscription_id", [""])[0]
        after = int(params.get("after", ["0"])[0] or 0)
        if not subscription_id or subscription_id not in observer.events._clients:
            self._error(404, "unknown subscription")
            return
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream; charset=utf-8")
        self.send_header("Cache-Control", "no-cache")
        self.send_header("Connection", "keep-alive")
        self.end_headers()
        self.wfile.write(b": connected\n\n")
        self.wfile.flush()

        last_heartbeat = time.monotonic()
        # Replay persisted events missed while disconnected.
        from .events import matches

        condition = observer.events._clients.get(subscription_id, {}).get("condition", {})
        replayed = observer.memory.get_events(limit=1000, after=after)
        for event in replayed:
            if not matches(condition, event):
                continue
            if not self._send_event(event):
                return
        if after > 0 and not replayed and after < observer.memory.stats()["min_event_id"]:
            self._send_event({
                "id": after, "type": "resync",
                "message": "requested events were pruned; call get_current_state",
            })
        while True:
            event = observer.events.next_event(subscription_id, timeout=1.0)
            if event is None:
                if time.monotonic() - last_heartbeat >= observer.config.heartbeat_seconds:
                    self.wfile.write(b": heartbeat\n\n")
                    self.wfile.flush()
                    last_heartbeat = time.monotonic()
                continue
            if not self._send_event(event):
                return

    def _send_event(self, event: dict) -> bool:
        try:
            self.wfile.write(
                f"id: {event.get('id', 0)}\nevent: {event.get('type','event')}\n"
                f"data: {json.dumps(event)}\n\n".encode("utf-8")
            )
            self.wfile.flush()
            return True
        except (BrokenPipeError, ConnectionResetError, OSError):
            return False
