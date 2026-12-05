"""Probe: verify the Saved links feature end to end against a live GUI.

Launches the GUI with AGENT_BROWSER_SAVED_LINKS pointed at a temp store
(never the user's real file), then through the MCP stdio server checks:
  1. browser_saved_links is advertised in tools/list
  2. query filter returns one matching link; no query returns all
  3. agent click/type on the Settings tab is refused (app-internal page)
  4. screenshots of the Settings page and merged New Tab chips
"""

import json
import os
import queue
import subprocess
import sys
import threading
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
EXE = ROOT / "target" / "release" / "agent-browser.exe"
STORE = Path(os.environ.get("TEMP", str(ROOT))) / "ab-saved-links-probe.json"
SETTINGS_SHOT = ROOT / "analysis_settings_probe.png"
NEWTAB_SHOT = ROOT / "analysis_newtab_saved_probe.png"

SEED = [
    {"label": "Facebook", "url": "https://facebook.com/probeuser"},
    {"label": "My Repo", "url": "github.com/probeuser/project"},
]


def main() -> int:
    STORE.write_text(json.dumps(SEED), encoding="utf-8")
    env = dict(os.environ, AGENT_BROWSER_SAVED_LINKS=str(STORE))
    gui = subprocess.Popen([str(EXE)], env=env,
                           stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    time.sleep(4.0)
    failures = []

    p = subprocess.Popen(
        [str(EXE), "mcp"], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
        stderr=subprocess.PIPE, text=True, bufsize=1, env=env,
    )
    q: queue.Queue[str] = queue.Queue()

    def reader() -> None:
        for line in p.stdout:
            q.put(line)
    threading.Thread(target=reader, daemon=True).start()

    def send(obj: dict) -> None:
        p.stdin.write(json.dumps(obj) + "\n")
        p.stdin.flush()

    def wait_for(req_id: int) -> dict:
        deadline = time.time() + 40
        while time.time() < deadline:
            try:
                line = q.get(timeout=0.3)
            except queue.Empty:
                continue
            try:
                msg = json.loads(line)
            except json.JSONDecodeError:
                continue
            if msg.get("id") == req_id:
                return msg
        raise TimeoutError(f"no reply for id {req_id}")

    def call(name: str, args: dict, req_id: int) -> dict:
        send({"jsonrpc": "2.0", "id": req_id, "method": "tools/call",
              "params": {"name": name, "arguments": args}})
        return wait_for(req_id)

    def text_of(resp: dict) -> str:
        try:
            return resp["result"]["content"][0]["text"]
        except Exception:
            return json.dumps(resp)

    send({"jsonrpc": "2.0", "id": 1, "method": "initialize",
          "params": {"protocolVersion": "2026-07-28", "capabilities": {},
                     "clientInfo": {"name": "probe", "version": "1"}}})
    wait_for(1)
    send({"jsonrpc": "2.0", "method": "notifications/initialized", "params": {}})

    tools = call("browser_help", {}, 2)
    names = [t["tool"] for t in json.loads(text_of(tools)).get("tools", [])]
    print("advertised:", "browser_saved_links" in names)
    if "browser_saved_links" not in names:
        failures.append("browser_saved_links missing from browser_help")

    one = json.loads(text_of(call("browser_saved_links", {"query": "face"}, 3)))
    print("query 'face':", one)
    if one.get("count") != 1 or one["links"][0]["label"] != "Facebook":
        failures.append(f"query filter wrong: {one}")

    all_links = json.loads(text_of(call("browser_saved_links", {}, 4)))
    print("all:", all_links)
    if all_links.get("count") != 2:
        failures.append(f"full list wrong: {all_links}")

    none = json.loads(text_of(call("browser_saved_links", {"query": "zzz"}, 5)))
    if none.get("count") != 0:
        failures.append(f"no-match query should be empty: {none}")

    open_settings = call("browser_new_tab",
                         {"url": "http://abterm.localhost/settings.html"}, 6)
    print("open settings:", text_of(open_settings)[:120])
    time.sleep(3.5)  # cold WebView2 first paint can exceed 1s

    vp = json.loads(text_of(call("browser_get_viewport", {}, 7)))["viewport"]
    blocked = call("browser_click",
                   {"x": vp["x"] + 300, "y": vp["y"] + 150, "button": "left"}, 8)
    blocked_text = text_of(blocked)
    print("click on settings:", blocked_text[:160])
    if "app-internal" not in blocked_text:
        failures.append(f"agent click on Settings was not refused: {blocked_text}")

    typed = call("browser_type", {"text": "SHOULD NOT LAND"}, 9)
    typed_text = text_of(typed)
    print("type on settings:", typed_text[:160])
    if "app-internal" not in typed_text:
        failures.append(f"agent type on Settings was not refused: {typed_text}")

    shot1 = call("browser_screenshot", {"path": str(SETTINGS_SHOT)}, 10)
    print("settings shot:", text_of(shot1)[:120])

    call("browser_focus_tab", {"index": 0}, 11)
    time.sleep(0.6)
    shot2 = call("browser_screenshot", {"path": str(NEWTAB_SHOT)}, 12)
    print("newtab shot:", text_of(shot2)[:120])

    p.terminate()
    subprocess.run(["taskkill", "/PID", str(gui.pid), "/T", "/F"],
                   capture_output=True)
    STORE.unlink(missing_ok=True)
    STORE.with_suffix(".json.tmp").unlink(missing_ok=True)

    print("FAILURES:", failures if failures else "none")
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())
