"""Active-tab page snapshot via Agent Browser's local MCP bridge.

The observer stays deterministic and never clicks. This source reads visible
DOM text and safe control metadata from the active tab only. It never switches
tabs, reads field values, or persists page contents.
"""

from __future__ import annotations

import json
import subprocess
import threading
import time
from pathlib import Path
from typing import Any

from .consent import utc_now

DEFAULT_EXE = Path.home() / "AppData/Local/Programs/Agent Browser/target/release/agent-browser.exe"
MAX_CONTROLS = 500
MAX_BRIDGE_OUTPUT_BYTES = 8 * 1024 * 1024


class PageTextSource:
    name = "agent_browser_dom"

    def __init__(
        self,
        exe: Path | None = None,
        timeout: float = 10.0,
        max_page_text_chars: int = 200_000,
    ):
        self.exe = Path(exe) if exe else DEFAULT_EXE
        self.timeout = timeout
        self.max_page_text_chars = max_page_text_chars
        self._too_large = False

    def read(self) -> dict:
        page_result, reason = self._run_bridge_tool("browser_page_text")
        if not page_result:
            return self._unsupported(reason or "Agent Browser returned no page snapshot")

        try:
            parsed = json.loads(page_result)
            if isinstance(parsed, str):
                parsed = json.loads(parsed)
        except (ValueError, TypeError):
            return self._unsupported("Agent Browser returned malformed page data")
        if not isinstance(parsed, dict):
            return self._unsupported("Agent Browser returned malformed page data")

        active_tab = parsed.get("active_tab")
        tabs = parsed.get("tabs")
        if (
            not isinstance(active_tab, int)
            or isinstance(active_tab, bool)
            or not isinstance(tabs, list)
            or parsed.get("safe_control_labels") is not True
        ):
            return self._unsupported(
                "Agent Browser must be updated for safe active-tab snapshots"
            )
        active_rows = [
            tab for tab in tabs
            if isinstance(tab, dict) and tab.get("active") is True
        ]
        if len(active_rows) != 1 or active_rows[0].get("index") != active_tab:
            return self._unsupported("active tab metadata is inconsistent")

        controls = self._controls(parsed.get("elements", []))
        text = parsed.get("text")
        text = text if isinstance(text, str) else ""
        text_truncated = parsed.get("text_truncated") is True
        if len(text) > self.max_page_text_chars:
            text = text[:self.max_page_text_chars]
            text_truncated = True

        supported = bool(text.strip() or controls)
        if not supported:
            return {
                "supported": False,
                "reason": "active page has no readable DOM text or safe controls",
                "url": parsed.get("url"),
                "title": parsed.get("title"),
                "active_tab": active_tab,
                "tabs": tabs,
                "text_truncated": text_truncated,
                "observed_at": utc_now(),
            }
        return {
            "supported": supported,
            "url": parsed.get("url"),
            "title": parsed.get("title"),
            "active_tab": active_tab,
            "tabs": tabs,
            "text": text,
            "text_truncated": text_truncated,
            "controls": controls,
            "safe_control_labels": True,
            "controls_truncated": bool(parsed.get("controls_truncated")) or (
                len(parsed.get("elements", [])) > MAX_CONTROLS
                if isinstance(parsed.get("elements"), list) else False
            ),
            "source": self.name,
            "observed_at": utc_now(),
        }

    def read_active_tab(self) -> dict[str, Any]:
        """Return metadata for the active tab without changing tab focus."""
        tab_result, reason = self._run_bridge_tool("browser_list_tabs")
        if not tab_result:
            return {"ok": False, "reason": reason or "Agent Browser returned no tab metadata"}

        try:
            parsed = json.loads(tab_result)
            if isinstance(parsed, str):
                parsed = json.loads(parsed)
        except (ValueError, TypeError):
            return {"ok": False, "reason": "Agent Browser returned malformed tab data"}
        if not isinstance(parsed, dict) or parsed.get("status") != "tabs":
            return {"ok": False, "reason": "Agent Browser returned malformed tab data"}

        tabs = parsed.get("tabs")
        if not isinstance(tabs, list):
            return {"ok": False, "reason": "Agent Browser returned malformed tab data"}
        active_rows = [
            tab for tab in tabs
            if isinstance(tab, dict) and tab.get("active") is True
        ]
        if len(active_rows) != 1:
            return {"ok": False, "reason": "active tab metadata is inconsistent"}
        active = active_rows[0]
        index = active.get("index")
        url = active.get("url")
        if not isinstance(index, int) or isinstance(index, bool) or not isinstance(url, str):
            return {"ok": False, "reason": "active tab metadata is invalid"}
        return {"ok": True, "index": index, "url": url}

    def _run_bridge_tool(self, tool_name: str) -> tuple[str | None, str | None]:
        """Run one metadata/text tool through the bounded local MCP bridge."""
        if not self.exe.is_file():
            return None, "Agent Browser executable not found"

        payload = "\n".join(json.dumps(message) for message in (
            {
                "jsonrpc": "2.0", "id": 1, "method": "initialize",
                "params": {
                    "protocolVersion": "2025-11-25",
                    "capabilities": {},
                    "clientInfo": {"name": "visual-observer", "version": "1"},
                },
            },
            {"jsonrpc": "2.0", "method": "notifications/initialized", "params": {}},
            {
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": {"name": tool_name, "arguments": {}},
            },
        )) + "\n"

        process: subprocess.Popen[str] | None = None
        stdout = ""
        self._too_large = False
        try:
            process = subprocess.Popen(
                [str(self.exe), "mcp"],
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=subprocess.DEVNULL,
                text=True,
                encoding="utf-8", errors="replace",
            )
            stdout = self._communicate_bounded(process, payload)
        except subprocess.TimeoutExpired:
            return None, "Agent Browser page snapshot timed out"
        except Exception as exc:
            if process is not None and process.poll() is None:
                process.kill()
                try:
                    process.wait(timeout=2)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait()
            return None, f"page text bridge failed: {type(exc).__name__}"

        if self._too_large:
            return None, "page snapshot too large"

        responses = self._responses(stdout)
        return self._tool_result(responses.get(2, {})), None

    def _communicate_bounded(self, process, payload: str) -> str:
        """Send the request and read stdout without buffering beyond the cap."""
        chunks: list[str] = []
        reader_state = {"bytes": 0, "too_large": False, "error": None}

        def drain_stdout() -> None:
            stream = process.stdout
            if stream is None:
                return
            try:
                while True:
                    chunk = stream.read(64 * 1024)
                    if not chunk:
                        return
                    if isinstance(chunk, bytes):
                        byte_chunk = chunk
                        text_chunk = chunk.decode("utf-8", errors="replace")
                    else:
                        text_chunk = chunk
                        byte_chunk = chunk.encode("utf-8", errors="replace")
                    reader_state["bytes"] += len(byte_chunk)
                    if reader_state["bytes"] > MAX_BRIDGE_OUTPUT_BYTES:
                        reader_state["too_large"] = True
                        process.kill()
                    elif not reader_state["too_large"]:
                        chunks.append(text_chunk)
            except Exception as exc:
                reader_state["error"] = exc

        reader = threading.Thread(target=drain_stdout, name="page-text-stdout", daemon=True)
        reader.start()
        try:
            if process.stdin is not None:
                process.stdin.write(payload)
                process.stdin.flush()
                process.stdin.close()
            try:
                process.wait(timeout=self.timeout)
            except subprocess.TimeoutExpired:
                self._kill_and_reap(process)
                reader.join(timeout=2)
                raise
            reader.join(timeout=2)
            if reader.is_alive():
                self._kill_and_reap(process)
                reader.join(timeout=2)
                raise subprocess.TimeoutExpired("agent-browser", self.timeout)
            if reader_state["error"] is not None:
                raise reader_state["error"]
        except Exception:
            if process.poll() is None:
                self._kill_and_reap(process)
            reader.join(timeout=2)
            raise

        self._too_large = bool(reader_state["too_large"])
        if self._too_large:
            return ""
        return "".join(chunks)

    @staticmethod
    def _kill_and_reap(process) -> None:
        if process.poll() is None:
            process.kill()
        try:
            process.wait(timeout=2)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()

    @staticmethod
    def _unsupported(reason: str) -> dict[str, Any]:
        return {"supported": False, "reason": reason, "observed_at": utc_now()}

    @staticmethod
    def _responses(stdout: str) -> dict[int, dict]:
        responses: dict[int, dict] = {}
        for line in stdout.splitlines():
            try:
                message = json.loads(line)
            except ValueError:
                continue
            if not isinstance(message, dict):
                continue
            message_id = message.get("id")
            if isinstance(message_id, int):
                responses[message_id] = message
        return responses

    @staticmethod
    def _tool_result(message: dict) -> str:
        if message.get("error"):
            return ""
        result = message.get("result")
        if not isinstance(result, dict):
            return ""
        content = result.get("content", [])
        if not isinstance(content, list):
            return ""
        for item in content:
            if isinstance(item, dict) and isinstance(item.get("text"), str):
                return item["text"]
        return ""

    @staticmethod
    def _controls(raw: Any) -> list[dict]:
        if not isinstance(raw, list):
            return []
        controls: list[dict] = []
        for item in raw[:MAX_CONTROLS]:
            if not isinstance(item, dict):
                continue
            w = item.get("screen_w", item.get("w"))
            h = item.get("screen_h", item.get("h"))
            x, y = item.get("screen_x", item.get("sx")), item.get("screen_y", item.get("sy"))
            if not all(isinstance(v, (int, float)) for v in (w, h, x, y)):
                continue
            w, h, x, y = int(w), int(h), int(x), int(y)
            controls.append({
                "id": str(item.get("id", "")),
                "tag": str(item.get("tag", "")),
                "role": str(item.get("role", "")),
                "input_type": str(item.get("input_type", "")),
                "label": str(item.get("label", "")),
                "bounds": [x - w // 2, y - h // 2, w, h],
                "coordinate_space": "screen",
                "observed_at": utc_now(),
                "redacted": str(item.get("input_type", "")).lower() == "password",
            })
        return controls
