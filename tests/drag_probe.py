"""Probe: verify agent drag, click-verify, and scroll_to end to end.

Launches the GUI, opens the test fixture, and through the MCP stdio server
checks:
  1. browser_drag_id on an HTML5 draggable card -> drop zone (dropped:true,
     page text shows CARD DROPPED)
  2. browser_drag space:page on a custom pointer-event slider (thumb moves)
  3. browser_drag space:screen (real OS mouse drag) on the same slider
  4. browser_click_id verify:true -> changed:true, then changed:false
  5. browser_scroll_to -> ok:true
  6. drags are refused on the app-internal Settings tab
  7. drag into a password field is refused (password_field)
"""

import json
import queue
import subprocess
import sys
import threading
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
EXE = ROOT / "target" / "release" / "agent-browser.exe"
FIXTURE = (ROOT / "tests" / "fixture.html").resolve()


def main() -> int:
    failures: list[str] = []
    # The pipe name is per-user: a leftover GUI from a crashed probe would own
    # it. Kill stale GUI instances (leave MCP bridges alone), like the launcher.
    subprocess.run(["powershell", "-NoProfile", "-Command",
                    "Get-CimInstance Win32_Process -Filter \"name='agent-browser.exe'\" | "
                    "Where-Object { $_.CommandLine -notmatch '\\bmcp\\b' } | "
                    "ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }"],
                   capture_output=True)
    time.sleep(1.0)
    gui = subprocess.Popen([str(EXE)],
                           stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    time.sleep(4.0)

    p = subprocess.Popen(
        [str(EXE), "mcp"], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
        stderr=subprocess.PIPE, text=True, bufsize=1,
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

    def jcall(name: str, args: dict, req_id: int) -> dict:
        raw = text_of(call(name, args, req_id))
        for _ in range(2):  # DOM-tool callbacks may double-encode JSON strings
            try:
                parsed = json.loads(raw)
            except json.JSONDecodeError:
                return {"_raw": raw}
            if isinstance(parsed, str):
                raw = parsed
                continue
            return parsed
        return {"_raw": raw}

    send({"jsonrpc": "2.0", "id": 1, "method": "initialize",
          "params": {"protocolVersion": "2026-07-28", "capabilities": {},
                     "clientInfo": {"name": "dragprobe", "version": "1"}}})
    wait_for(1)
    send({"jsonrpc": "2.0", "method": "notifications/initialized", "params": {}})

    call("browser_focus", {}, 2)
    nav = call("browser_navigate", {"url": FIXTURE.as_uri()}, 3)
    print("navigate:", text_of(nav)[:100])
    time.sleep(1.5)
    import re
    m = re.search(r"opened tab (\d+)", text_of(nav))
    fixture_tab = int(m.group(1)) if m else 4

    layout = jcall("browser_layout", {"refresh": True}, 4)
    elements = layout.get("elements", [])
    print("layout elements:", len(elements))
    by_label = {}
    for el in elements:
        label = (el.get("label") or "").strip()
        if label:
            by_label.setdefault(label, el)

    card = by_label.get("Drag card")
    drop = by_label.get("Drop target zone")
    thumb = by_label.get("Custom slider thumb")
    button_a = by_label.get("Button A")
    if not all([card, drop, thumb, button_a]):
        labels = [(el.get("id"), el.get("role"), (el.get("label") or "")[:24]) for el in elements]
        failures.append(f"layout missing elements: card={bool(card)} drop={bool(drop)} "
                        f"thumb={bool(thumb)} buttonA={bool(button_a)}; labels={labels}")

    # 1. HTML5 DnD: card -> drop zone
    if card and drop:
        resp = call("browser_drag_id", {"from": card["id"], "to": drop["id"]}, 5)
        print("drag_id full response:", json.dumps(resp)[:400])
        raw = text_of(resp)
        try:
            d = json.loads(raw)
            if isinstance(d, str):
                d = json.loads(d)
        except json.JSONDecodeError:
            d = {"_raw": raw}
        if d.get("path") != "html5":
            failures.append(f"expected html5 drag path: {d}")
        if d.get("dropped") is not True:
            failures.append(f"expected dropped:true: {d}")
        page = jcall("browser_page_text", {}, 6)
        if "CARD DROPPED" not in json.dumps(page):
            failures.append("page text does not show CARD DROPPED")
        time.sleep(0.5)
        layout = jcall("browser_layout", {"refresh": True}, 7)
        elements = layout.get("elements", [])
        by_label = {}
        for el in elements:
            lbl = (el.get("label") or "").strip()
            if lbl:
                by_label.setdefault(lbl, el)
        card = by_label.get("Drag card")
        drop = by_label.get("Drop target zone")
        thumb = by_label.get("Custom slider thumb")
        button_a = by_label.get("Button A")

    # 2. Page-space synthetic drag on the custom slider
    if thumb:
        px, py = thumb.get("page_x"), thumb.get("page_y")
        print("thumb page coords:", px, py, "screen:", thumb.get("sx"), thumb.get("sy"))
        d = jcall("browser_drag", {"from_x": px, "from_y": py,
                                   "to_x": px + 146, "to_y": py,
                                   "space": "page", "steps": 12}, 8)
        print("drag page:", d)
        if d.get("path") != "pointer":
            failures.append(f"expected pointer drag path: {d}")
        if d.get("moved") is not True:
            failures.append(f"thumb did not move (page drag): {d}")
        call("browser_screenshot", {"path": str(ROOT / "analysis_drag_page.png")}, 9)
        page = jcall("browser_page_text", {}, 10)
        flat = json.dumps(page)
        if "SLIDER MOVED" not in flat:
            failures.append("slider status not updated after page drag")
    else:
        failures.append("thumb not found; page-space drag skipped")

    # 3. Real OS drag on the same slider (screen space)
    if thumb:
        sx, sy = thumb.get("sx"), thumb.get("sy")
        d = jcall("browser_drag", {"from_x": sx, "from_y": sy,
                                   "to_x": sx - 60, "to_y": sy,
                                   "space": "screen", "steps": 12}, 10)
        print("drag screen:", d)
        if "dragged" not in json.dumps(d) and d.get("ok") is not True:
            failures.append(f"OS drag did not report success: {d}")
        page = jcall("browser_page_text", {}, 11)
        if "SLIDER MOVED" not in json.dumps(page):
            failures.append("slider status not updated after OS drag")

    # 4. Click verify: first click changes the page, second does not
    if button_a:
        v1 = jcall("browser_click_id", {"id": button_a["id"], "verify": True}, 12)
        print("click verify 1:", v1)
        if v1.get("changed") is not True:
            failures.append(f"first verify click should be changed:true: {v1}")
        v2 = jcall("browser_click_id", {"id": button_a["id"], "verify": True}, 13)
        print("click verify 2:", v2)
        if v2.get("changed") is not False:
            failures.append(f"second verify click should be changed:false: {v2}")
    else:
        failures.append("Button A not found; verify clicks skipped")

    # 5. scroll_to
    layout = jcall("browser_layout", {"refresh": True}, 14)
    elements = layout.get("elements", [])
    if elements:
        last = elements[-1]["id"]
        s = jcall("browser_scroll_to", {"id": last}, 15)
        print("scroll_to:", s)
        if s.get("status") != "ok":
            failures.append(f"scroll_to failed: {s}")

    # 6. drags refused on the app-internal Settings tab
    call("browser_new_tab", {"url": "http://abterm.localhost/settings.html"}, 16)
    time.sleep(2.0)
    layout = jcall("browser_layout", {"refresh": True}, 17)
    els = layout.get("elements", [])
    if len(els) >= 2:
        blocked = jcall("browser_drag_id", {"from": els[0]["id"], "to": els[1]["id"]}, 18)
        raw = json.dumps(blocked)
        print("drag on settings:", raw[:140])
        if "app-internal" not in raw:
            failures.append(f"drag on Settings tab was not refused: {raw[:200]}")

    # 7. drag into the password field is refused
    call("browser_focus_tab", {"index": fixture_tab}, 19)
    time.sleep(0.5)
    layout = jcall("browser_layout", {"refresh": True}, 20)
    elements = layout.get("elements", [])
    by_label = {}
    for el in elements:
        lbl = (el.get("label") or "").strip()
        if lbl:
            by_label.setdefault(lbl, el)
    card = by_label.get("Drag card")
    pw = next((el for el in elements if el.get("input_type") == "password"), None)
    if card and pw:
        d = jcall("browser_drag_id", {"from": card["id"], "to": pw["id"]}, 21)
        print("drag to password:", d)
        if d.get("reason") != "password_field":
            failures.append(f"drag to password field was not refused: {d}")
    else:
        labels = [(el.get("id"), el.get("role"), (el.get("label") or "")[:24]) for el in elements]
        failures.append(f"password-refusal setup missing: card={bool(card)} pw={bool(pw)}; labels={labels}")

    # 8. page_state: one call with fresh IDs + media inventory
    resp22 = call("browser_page_state", {}, 22)
    print("page_state raw:", json.dumps(resp22)[:400])
    st = jcall("browser_page_state", {}, 25)
    media_tags = [m.get("tag") for m in st.get("media", [])]
    print("page_state media:", media_tags, "controls:", len(st.get("controls") or []))
    if "canvas" not in media_tags:
        failures.append(f"page_state missing canvas: {media_tags}")
    if not st.get("controls"):
        failures.append("page_state missing controls")

    # 9. element-region screenshot -> downscaled JPEG
    layout = jcall("browser_layout", {"refresh": True}, 23)
    els = layout.get("elements", [])
    if els:
        resp = call("browser_screenshot",
                    {"path": str(ROOT / "analysis_region_probe.png"), "id": els[0]["id"]}, 24)
        raw = text_of(resp)
        print("region shot:", raw[:160])
        region_path = ROOT / "analysis_region_probe.jpg"
        if not region_path.exists():
            failures.append(f"region screenshot did not produce a JPEG: {raw[:200]}")

    p.terminate()
    subprocess.run(["taskkill", "/PID", str(gui.pid), "/T", "/F"], capture_output=True)

    print("FAILURES:", failures if failures else "none")
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())
