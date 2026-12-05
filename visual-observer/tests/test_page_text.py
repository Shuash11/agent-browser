"""MCP bridge tests that never launch or inspect the user's real browser."""

from __future__ import annotations

import json
import io
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from observer.page_text import PageTextSource


class FakeInput(io.StringIO):
    def __init__(self):
        super().__init__()
        self.payload = ""

    def close(self):
        self.payload = super().getvalue()
        super().close()

    def getvalue(self):
        if self.closed:
            return self.payload
        return super().getvalue()


def mcp_response(message_id: int, result: dict) -> str:
    return json.dumps({"jsonrpc": "2.0", "id": message_id, "result": result})


def tool_text(value: dict) -> dict:
    return {"content": [{"type": "text", "text": json.dumps(value)}]}


class FakeProcess:
    def __init__(self, stdout: str = "", timeout: bool = False):
        self.stdin = FakeInput()
        self.stdout = io.StringIO(stdout)
        self.timeout = timeout
        self.returncode = None
        self.killed = False
        self.wait_calls = 0
        self.payload = ""

    def wait(self, timeout=None):
        self.wait_calls += 1
        if self.timeout and not self.killed and self.wait_calls == 1:
            raise subprocess.TimeoutExpired("agent-browser", timeout)
        if self.returncode is None:
            self.returncode = 0 if not self.killed else -9
        self.payload = self.stdin.getvalue()
        return self.returncode

    def poll(self):
        return self.returncode

    def kill(self):
        self.killed = True
        self.returncode = -9


class PageTextSourceTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.exe = Path(self.tmp.name) / "agent-browser.exe"
        self.exe.touch()

    def tearDown(self):
        self.tmp.cleanup()

    def responses(self, page: dict, tabs: list[dict] | None = None) -> str:
        if tabs is not None:
            page = dict(page)
            page["tabs"] = tabs
        return "\n".join((
            mcp_response(1, {"protocolVersion": "2025-11-25"}),
            mcp_response(2, tool_text(page)),
        )) + "\n"

    def test_reads_safe_active_snapshot_without_switching_tabs(self):
        page = {
            "title": "Current page",
            "url": "https://example.test/current",
            "text": "visible page text and draft",
            "active_tab": 0,
            "tabs": [
                {"index": 0, "title": "Current page", "url": "https://example.test/current", "active": True},
                {"index": 1, "title": "Background", "url": "https://example.test/other", "active": False},
            ],
            "safe_control_labels": True,
            "elements": [{
                "id": "e1", "tag": "INPUT", "role": "textbox", "input_type": "text",
                "label": "Search", "screen_x": 110, "screen_y": 220, "w": 100, "h": 20,
            }],
        }
        process = FakeProcess(self.responses(page))
        with patch("observer.page_text.subprocess.Popen", return_value=process):
            snapshot = PageTextSource(self.exe).read()

        self.assertTrue(snapshot["supported"])
        self.assertIn("observed_at", snapshot)
        self.assertNotIn("timestamp", snapshot)
        self.assertEqual(snapshot["text"], "visible page text and draft")
        self.assertEqual(snapshot["active_tab"], 0)
        self.assertEqual(len(snapshot["tabs"]), 2)
        self.assertEqual(snapshot["controls"][0]["id"], "e1")
        self.assertEqual(snapshot["controls"][0]["label"], "Search")
        self.assertEqual(snapshot["controls"][0]["bounds"], [60, 210, 100, 20])
        self.assertNotIn("value", snapshot["controls"][0])
        self.assertIn('"name": "browser_page_text"', process.payload)
        self.assertNotIn('"name": "browser_list_tabs"', process.payload)
        self.assertNotIn("focus_tab", process.payload)
        self.assertEqual(process.returncode, 0)

    def test_discards_snapshot_when_active_tab_changed(self):
        page = {
            "title": "Page one",
            "url": "https://example.test/one",
            "text": "private text",
            "active_tab": 0,
            "tabs": [{"index": 0, "url": "https://example.test/one", "active": True}],
            "safe_control_labels": True,
            "elements": [],
        }
        inconsistent_tabs = [{"index": 1, "url": "https://example.test/two", "active": True}]
        process = FakeProcess(self.responses(page, inconsistent_tabs))
        with patch("observer.page_text.subprocess.Popen", return_value=process):
            snapshot = PageTextSource(self.exe).read()

        self.assertFalse(snapshot["supported"])
        self.assertEqual(snapshot["reason"], "active tab metadata is inconsistent")
        self.assertIn("observed_at", snapshot)
        self.assertNotIn("timestamp", snapshot)

    def test_legacy_page_text_never_triggers_unsafe_layout_scan(self):
        page = {"title": "Legacy", "url": "https://example.test/", "text": "text"}
        process = FakeProcess(self.responses(page))
        with patch("observer.page_text.subprocess.Popen", return_value=process):
            snapshot = PageTextSource(self.exe).read()

        self.assertFalse(snapshot["supported"])
        self.assertIn("updated", snapshot["reason"])
        self.assertIn("observed_at", snapshot)
        self.assertNotIn("timestamp", snapshot)
        self.assertNotIn("browser_layout", process.payload)
        self.assertNotIn("browser_list_tabs", process.payload)

    def test_uses_physical_screen_dimensions_when_present(self):
        page = {
            "title": "Current page",
            "url": "https://example.test/current",
            "text": "text",
            "active_tab": 0,
            "tabs": [{"index": 0, "url": "https://example.test/current", "active": True}],
            "safe_control_labels": True,
            "elements": [{
                "id": "e1", "tag": "INPUT", "role": "textbox", "input_type": "text",
                "label": "Search", "screen_x": 110, "screen_y": 220,
                "w": 50, "h": 10, "screen_w": 100, "screen_h": 20,
            }],
        }
        process = FakeProcess(self.responses(page))
        with patch("observer.page_text.subprocess.Popen", return_value=process):
            snapshot = PageTextSource(self.exe).read()

        self.assertEqual(snapshot["controls"][0]["bounds"], [60, 210, 100, 20])

    def test_truncates_page_text_at_configured_limit(self):
        page = {
            "title": "Current page",
            "url": "https://example.test/current",
            "text": "abcdef",
            "active_tab": 0,
            "tabs": [{"index": 0, "url": "https://example.test/current", "active": True}],
            "safe_control_labels": True,
            "elements": [],
        }
        process = FakeProcess(self.responses(page))
        with patch("observer.page_text.subprocess.Popen", return_value=process):
            snapshot = PageTextSource(self.exe, max_page_text_chars=4).read()

        self.assertEqual(snapshot["text"], "abcd")
        self.assertTrue(snapshot["text_truncated"])

    def test_preserves_gui_controls_truncated_flag_at_control_cap(self):
        elements = [{
            "id": f"e{index}", "tag": "BUTTON", "role": "button",
            "input_type": "", "label": f"Button {index}",
            "screen_x": 10, "screen_y": 20, "w": 10, "h": 10,
        } for index in range(500)]
        page = {
            "title": "Current page",
            "url": "https://example.test/current",
            "text": "text",
            "active_tab": 0,
            "tabs": [{"index": 0, "url": "https://example.test/current", "active": True}],
            "safe_control_labels": True,
            "controls_truncated": True,
            "elements": elements,
        }
        process = FakeProcess(self.responses(page))
        with patch("observer.page_text.subprocess.Popen", return_value=process):
            snapshot = PageTextSource(self.exe).read()

        self.assertTrue(snapshot["controls_truncated"])
        self.assertEqual(len(snapshot["controls"]), 500)

    def test_honors_gui_text_truncated_flag(self):
        page = {
            "title": "Current page",
            "url": "https://example.test/current",
            "text": "abc",
            "text_truncated": True,
            "active_tab": 0,
            "tabs": [{"index": 0, "url": "https://example.test/current", "active": True}],
            "safe_control_labels": True,
            "elements": [],
        }
        process = FakeProcess(self.responses(page))
        with patch("observer.page_text.subprocess.Popen", return_value=process):
            snapshot = PageTextSource(self.exe).read()

        self.assertTrue(snapshot["text_truncated"])

    def test_rejects_oversized_bridge_output(self):
        process = FakeProcess("x" * (8 * 1024 * 1024 + 1))
        with patch("observer.page_text.subprocess.Popen", return_value=process):
            snapshot = PageTextSource(self.exe).read()

        self.assertFalse(snapshot["supported"])
        self.assertEqual(snapshot["reason"], "page snapshot too large")
        self.assertTrue(process.killed)
        self.assertIsNotNone(process.returncode)

    def test_reads_active_tab_metadata_without_switching_tabs(self):
        tabs = {
            "status": "tabs",
            "tabs": [
                {"index": 0, "title": "One", "url": "https://example.test/one", "active": False},
                {"index": 1, "title": "Two", "url": "https://example.test/two", "active": True},
            ],
        }
        process = FakeProcess(self.responses(tabs))
        with patch("observer.page_text.subprocess.Popen", return_value=process):
            active = PageTextSource(self.exe).read_active_tab()

        self.assertEqual(active, {"ok": True, "index": 1, "url": "https://example.test/two"})
        self.assertIn('"name": "browser_list_tabs"', process.payload)
        self.assertNotIn("focus_tab", process.payload)

    def test_timeout_kills_and_reaps_helper(self):
        process = FakeProcess(timeout=True)
        with patch("observer.page_text.subprocess.Popen", return_value=process):
            result = PageTextSource(self.exe, timeout=0.01).read()
        self.assertFalse(result["supported"])
        self.assertEqual(result["reason"], "Agent Browser page snapshot timed out")
        self.assertIn("observed_at", result)
        self.assertNotIn("timestamp", result)
        self.assertTrue(process.killed)
        self.assertGreaterEqual(process.wait_calls, 2)


if __name__ == "__main__":
    unittest.main(verbosity=2)
