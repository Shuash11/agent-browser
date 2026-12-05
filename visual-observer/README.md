# Visual Observer

A local, LLM-free background service that observes eligible Windows UIA windows and the active Agent Browser tab through an authenticated localhost API.

Pipeline: **SEE → DETECT → TRACK → RECORD → RESPOND**.

The observer never clicks or types. Agent Browser remains the separate action controller.

## Current implementation (MVP)

- Screen capture via Pillow (`ImageGrab`), frames held in memory only.
- Consent-gated capture with `grant/revoke/status` CLI. Agent Browser auto-grants on first run by user choice; later revocation blocks observer reads and clears the live browser snapshot.
- NumPy downsampled change detection; UIA and page snapshots also refresh on bounded schedules, independent of pixel changes.
- Windows UI Automation scans all visible non-excluded application windows, with window-scoped element IDs and bounded scan budgets.
- Changed image/canvas regions get a compact visual signature and a `visual_region_changed` event, so areas with no DOM or UIA elements are still observed.
- The active browser tab snapshot includes visible page text, safe control labels, and tab metadata. It never switches tabs or reads background-tab contents. Visible editable drafts may appear in page text; input/password values are never read.
- Browser text, DOM control labels, and full URLs are kept out of SQLite history. Existing UIA control-name history remains subject to local retention settings.
- Element records with timestamp, source, bounds, freshness, and `confidence: null` for deterministic UIA results.
- SQLite observation/event memory with retention and deletion controls.
- Local HTTP API + SSE event stream.
- Status file with CPU/RSS, frame count, and processing health.
- Visible always-on-top monitoring indicator (disable with `--no-indicator`).

Not in MVP: OCR, object detection, VLMs, cloud image analysis, multi-monitor, remote observation, screenshot retention.

## Automatic start

Agent Browser spawns the observer automatically when its GUI starts. On first run it grants consent via `--auto-grant` (retained by user choice); a later explicit revocation is respected and will not be overridden. The observer child exits with the app. Set `AGENT_BROWSER_NO_OBSERVER=1` to disable auto-start for a session.

The launcher script is still available for manual use.

## Quick start

```bash
# Standalone observer: explicitly grant consent before starting
python run_observer.py --grant-consent

# run (indicator visible, API on 127.0.0.1:18765)
python run_observer.py

# short verification run
python run_observer.py --run-seconds 30 --fps 2

# stop monitoring without deleting data
python run_observer.py --revoke-consent
```

## MCP integration

OpenCode configs include a `visual-observer` MCP server with 18 `observer_*` tools. The bridge (`mcp_server.py`) uses only stdlib and talks to the local API. The observer service auto-starts with Agent Browser under the retained first-run auto-grant behavior, or can be run manually after consent is granted.

The observer prints the API-token file path at startup; use `run_observer.py --show-token` only when you explicitly need to display the token.

See `INSTALLATION.md`, `CONFIGURATION.md`, `API_DOCUMENTATION.md`, and `ARCHITECTURE.md`.

## Privacy

The observer service and API run locally. Page text returned through MCP may be included in requests to whichever OpenCode provider the user configured; hosted-provider data handling depends on that provider. First-run auto-grant is retained by user choice. Browser control labels never use input values, and UIA password controls are redacted. Browser page text and DOM labels are not stored in SQLite; URL strings are redacted at the history-write boundary while ordinary UIA element names remain subject to local retention settings. Existing history is not migrated or rewritten. Screenshots are never written by default. The API binds only to loopback and requires a token. All stored observer data can be deleted.
