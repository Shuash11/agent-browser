#!/usr/bin/env python3
"""Minimal stdio MCP bridge for Visual Observer.

Uses only the standard library. Talks to the observer's authenticated
localhost API; it does not perform capture or perception itself.
"""

from __future__ import annotations

import json
import os
import sys
import urllib.error
import urllib.request
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parent
DATA_DIR = Path(os.environ.get("VISUAL_OBSERVER_DATA_DIR", str(ROOT / "data")))
BASE = f"http://127.0.0.1:{os.environ.get('VISUAL_OBSERVER_PORT', '18765')}/v1"

TOOLS = [
    ("observer_get_current_state", "Latest desktop state and active-tab page snapshot with freshness.", {}),
    ("observer_get_recent_events", "Recent visual events with IDs.", {
        "limit": {"type": "integer", "default": 50},
        "after_event_id": {"type": "integer", "default": 0},
        "type": {"type": "string"},
    }),
    ("observer_search_history", "Search stored observations by time and text.", {
        "start": {"type": "string"}, "end": {"type": "string"},
        "text": {"type": "string"}, "limit": {"type": "integer", "default": 50},
    }),
    ("observer_get_element_location", "Locate a detected element by ID or text.", {
        "element_id": {"type": "string"}, "text": {"type": "string"},
    }),
    ("observer_get_observer_status", "Observer health, resource usage, capture stats.", {}),
    ("observer_get_consent_status", "Current monitoring consent state.", {}),
    ("observer_subscribe_event", "Subscribe to visual events; returns SSE URL.", {
        "condition": {"type": "object"},
    }),
    ("observer_unsubscribe_event", "Remove an event subscription.", {
        "subscription_id": {"type": "string"},
    }),
    ("observer_pause", "Pause observer capture and clear the live browser-page snapshot.", {}),
    ("observer_resume", "Resume screen capture.", {}),
    ("observer_get_visual_regions", "Recent canvas/image region changes with visual signatures.", {
        "limit": {"type": "integer", "default": 20},
    }),
    ("observer_get_page_text", "Read active-tab text, safe control labels, and tab metadata. Editable drafts may be included; input/password values are never read.", {}),
    ("observer_get_inputs", "Locate UIA and active-tab text fields by safe labels only; values are never read and password fields are redacted.", {}),
    ("observer_get_actionable_elements", "Fresh UIA and active-tab DOM controls with the correct suggested tool.", {}),
    ("observer_plan_action", "One-call observe-and-plan: returns a verified action plan (never clicks). Call refresh first for latest coordinates.", {
        "goal": {"type": "string"},
        "kind": {"type": "string"},
        "refresh": {"type": "boolean", "default": True},
    }),
    ("observer_wait_for_event", "Wait for a matching visual event.", {
        "condition": {"type": "object"}, "timeout_ms": {"type": "integer", "default": 5000},
    }),
    ("observer_mark_action_baseline", "Snapshot the current frame as the verification baseline.", {
        "region": {"type": "array", "items": {"type": "integer"}},
    }),
    ("observer_verify_action", "Verify the screen changed after an action; optional region=[x,y,w,h].", {
        "region": {"type": "array", "items": {"type": "integer"}},
        "timeout_ms": {"type": "integer", "default": 5000},
    }),
]


def token() -> str:
    path = DATA_DIR / "api-token.txt"
    return path.read_text(encoding="ascii").strip() if path.is_file() else ""


def call_api(operation: str, params: dict[str, Any]) -> dict[str, Any]:
    body = json.dumps({"operation": operation.removeprefix("observer_"), "params": params}).encode()
    req = urllib.request.Request(
        BASE + "/operations", data=body,
        headers={"Authorization": "Bearer " + token(), "Content-Type": "application/json"},
        method="POST",
    )
    try:
        with urllib.request.urlopen(req, timeout=15) as response:
            return json.loads(response.read())
    except urllib.error.HTTPError as exc:
        detail = exc.read().decode("utf-8", "replace")[:300]
        return {"ok": False, "error": f"HTTP {exc.code}: {detail}"}
    except Exception as exc:
        return {"ok": False, "error": f"observer unavailable: {exc}"}


def send(message: dict[str, Any]) -> None:
    sys.stdout.write(json.dumps(message) + "\n")
    sys.stdout.flush()


def main() -> int:
    for line in sys.stdin:
        try:
            message = json.loads(line)
        except ValueError:
            continue
        method = message.get("method")
        msg_id = message.get("id")
        if method == "initialize":
            send({
                "jsonrpc": "2.0", "id": msg_id,
                "result": {
                    "protocolVersion": "2024-11-05",
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "visual-observer", "version": "0.1.0"},
                },
            })
        elif method == "notifications/initialized":
            continue
        elif method == "tools/list":
            tools = [
                {
                    "name": name,
                    "description": description,
                    "inputSchema": {"type": "object", "properties": schema},
                }
                for name, description, schema in TOOLS
            ]
            send({"jsonrpc": "2.0", "id": msg_id, "result": {"tools": tools}})
        elif method == "tools/call":
            params = message.get("params") or {}
            name = params.get("name", "")
            args = dict(params.get("arguments") or {})
            if name == "observer_plan_action" and args.pop("refresh", True):
                refreshed = call_api("refresh_observation", {})
                if not refreshed.get("ok", True):
                    result = refreshed
                    text = json.dumps(result.get("data", result), indent=2)
                    send({
                        "jsonrpc": "2.0", "id": msg_id,
                        "result": {
                            "content": [{"type": "text", "text": text}],
                            "isError": True,
                        },
                    })
                    continue
            result = call_api(name, args)
            text = json.dumps(result.get("data", result), indent=2)
            send({
                "jsonrpc": "2.0", "id": msg_id,
                "result": {
                    "content": [{"type": "text", "text": text}],
                    "isError": not result.get("ok", True),
                },
            })
        elif method == "ping":
            send({"jsonrpc": "2.0", "id": msg_id, "result": {}})
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
