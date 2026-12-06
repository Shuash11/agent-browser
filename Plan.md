# Plan — Agent Browser (Rust, MCP-controlled)

## Goal and acceptance criteria
A Windows desktop app with a **left side panel of tabs** and a **main WebView page**, where the user signs in manually. OpenCode controls it through a **local MCP stdio server** using screenshot + mouse + scroll + keyboard tools. The agent may act **only inside the currently visible page panel**; it cannot create tabs/windows or navigate on its own.

Acceptance:
1. `cargo build --release` succeeds on Rust 1.99 / Windows 11.
2. Launching `agent-browser` opens a window with a tab strip side panel and a working WebView.
3. OpenCode can call MCP tools to screenshot the page viewport, move/click, scroll, and type text/URLs; every action is reflected in the GUI.
4. Actions outside the content viewport are rejected; password-field typing is rejected.
5. Every action is appended to a local JSONL log.
6. End-to-end test on a local HTML fixture proves click → visible state change → screenshot evidence.

## Confirmed findings / assumptions
- Confirmed: Rust 1.99.1 and Cargo 1.99.1 installed; Windows 11 target.
- Confirmed: repo already uses `opencode.jsonc` with local MCP servers started via command arrays (no network port required).
- Assumed: WebView2 runtime is present on Windows 11 (to be confirmed by research/build).
- Pending: researcher report on `wry`/`tao`/`enigo`/screenshot/MCP crate APIs and versions.

## Verified crate versions (research + crates.io)
wry 0.57.3, tao 0.37.3, enigo 0.6.1, screenshots 0.8.7, rmcp 3.11.0, tokio 1.54.1, windows-sys 0.61, url 2, serde/serde_json 1. `build_as_child` + `with_bounds` verified for two WebViews in one tao window; `evaluate_script_with_callback` runs in cross-origin top-level pages; Tokio named pipes used for local IPC.

## Chosen approach
Single Rust binary with two subcommands:
- `agent-browser` — GUI process. Owns the tao window(s), wry WebViews, tab manager, and an IPC listener.
- `agent-browser mcp` — MCP stdio server launched by OpenCode. Exposes browser tools; forwards commands to the GUI over a **local named pipe** (no TCP exposure).

Modules (idiomatic Rust modules with clear ownership, no forced OOP hierarchy):
- `app` — window/event loop, WebView lifecycle, IPC thread.
- `tabs` — tab list, selection, per-tab URL/title; side-panel state.
- `control` — viewport bounds, action validation, enigo input, screenshot capture.
- `policy` — viewport scoping, credential-field block, action log.
- `ipc` — serde message enum + named pipe transport.
- `mcp_server` — JSON-RPC tool definitions over stdio.

## Ordered work packages
1. Research crate/API details (background specialist) → fill in versions and skeletons here.
2. Project scaffold + protocol/IPC types + tests for message round-trip.
3. GUI shell: root window, tab-panel child window, content child window, tab add/select/close.
4. Control layer: screenshot region, click/move/scroll/type via enigo, viewport validation, password check, JSONL logging.
5. MCP stdio server: tools with JSON schemas, forwarding over named pipe, error responses.
6. Integration: build, run local fixture page, drive it via MCP tools, inspect screenshots.
7. Register MCP server in `opencode.jsonc` (only after passing tests) and document usage.

## Delegation rationale
- `researcher` verifies external crate APIs/versions (fresh context, authoritative docs) — lead does not duplicate.
- Remaining implementation done by lead with incremental checks due to tight coupling between window, WebView, IPC, and input layers.

## Risks and verification
- **Credential safety (must mitigate):** agent never receives cookies/passwords; typing into `input[type=password]` rejected via in-page JS check before keystrokes. No generic JS-eval tool exposed.
- **Scope violation:** all coordinates checked against content viewport; no tab/window creation command; no navigate command.
- **Windows focus/input races:** bring content window to foreground before input; verify with screenshot after each action.
- **WebView2 dependency:** verify runtime present; if missing, app reports clearly.
- Verification: cargo test (unit), cargo build --release, manual fixture-page run with screenshot evidence.

## Completion conditions
All acceptance criteria met with observed evidence; no unverified claims; limitations stated.

## Status (2026-11-24)
Rebuilt the left panel as an embedded OpenCode terminal: MIT-licensed xterm.js 6.0.0 + addon-fit 0.11.0 assets under `assets/terminal/`, portable-pty 0.9.0 ConPTY, custom protocol `abterm` for IPC (file:// does not deliver IPC), output buffering until the page is ready, PTY resize from xterm fit. Added a draggable 8 px splitter and left/bottom docking with live viewport updates. Verified: OpenCode TUI renders in the panel, MCP click/type still work, `browser_dock bottom` changed the page viewport to 1600×442 and rendered the page above the terminal.

## Status: Settings → Saved links (2026-12-06) — implemented, verified

All work packages done; `cargo test` 44/44, `cargo build --release` exit 0.

Verified with live-GUI probe (`tests/saved_links_probe.py`, GUI pointed at a temp store via AGENT_BROWSER_SAVED_LINKS so the user's real file was never touched):
- `browser_saved_links` advertised in browser_help; query "face" → exactly the Facebook entry; no query → both seeded entries (bare-host URL normalized to https://); no-match query → count 0.
- Agent `browser_click` and `browser_type` on the active Settings tab refused with the app-internal-page error (WP5 E2E).
- Screenshot evidence: Settings page renders with saved rows pre-filled (analysis_settings_probe.png); New Tab grid shows the saved Facebook chip with the green personalized dot plus the custom "My Repo" chip (analysis_newtab_saved_probe.png).

Verified by code review / identical-to-proven-pattern only (disclosed): the terminal-header Settings button uses the exact `files_toggle` message path, which is user-proven; the Settings-tab Save handler calls the unit-tested `saved_links::save` and re-injects into open app pages, but the full human click-through (button → edit → Save → file written) awaits daily use.

Known behavior: an agent-created tab needs a moment for first WebView2 paint (~1–3.5s) before screenshots show its content; this predates the feature.

## Status: Agent drag + click verify + scroll_to (2026-12-06) — implemented, verified

All slices done; `cargo test` 45/45, `cargo build --release` exit 0, `tests/drag_probe.py` exit 0 against the live GUI with the fixture:
- `browser_drag_id` card→drop zone: `{path:"html5", overAccepted:true, dropped:true}`; page text shows CARD DROPPED.
- `browser_drag space:"page"` on the custom slider: `{path:"pointer", moved:true}`; status shows SLIDER MOVED.
- `browser_drag space:"screen"` (real OS drag, interpolated moves, auto-focus): succeeded; slider updated.
- `browser_click_id verify:true` → `{changed:true}` on the first click (status text changes), `{changed:false}` on the repeat — both paths proven.
- `browser_scroll_to` → ok; drags refused on the Settings tab (app-internal rule); drag whose endpoint is a password field refused (`password_field`) via the in-page probe; both OS-drag endpoints checked through the password chain (`password_check_js_points`).

Verified in code review only (disclosed): the chrome-exclusion two-point check for OS drags and the `[role=slider]`/`[draggable]` selector alignment across layout/click/drag/scroll sets (kept in one shared const plus two legacy string copies that were updated together).

Debugging notes baked into the code: wry's `evaluate_script_with_callback` returns an empty string when the page script throws (wry 0.57.3 webview2/mod.rs:1491) — both new page scripts wrap their bodies in try/catch and report `{reason:"js_error"}`; `ExecuteScriptWithResult` does NOT await promises, so click-verify compares fingerprints synchronously (detects the click's synchronous page reactions; async effects need browser_layout or a screenshot).

## Feature: Agent drag + click verify + scroll_to (2026-12-06)

User-approved scope: both drag tiers, click verify option, implement now.

1. `browser_drag_id {from,to,steps?}` — synthetic in-page drag between two layout elements (HTML5 DnD dispatch with real DataTransfer when `draggable`, else pointer down/move/up sequence); returns {path, dropped/overAccepted, moved}.
2. `browser_drag {from,to,space,steps}` — space:"page" (default per docs) synthetic pointer drag at page coords (sliders, canvas-2D); space:"screen" real OS drag via enigo (focus → press → interpolated moves → release) for isTrusted-strict sites and WebGL.
3. `verify:true` on browser_click / browser_click_id — DOM click at the same point + fingerprint compare (URL, control count, text length, scroll) after ~300 ms; returns changed:true/false. Uses WebView2 promise-resolving ExecuteScript (single evaluation, true pre-click baseline).
4. `browser_scroll_to {id}` — scroll a layout element into center view by ID.
5. Safety: drag endpoints pass the password-field check (both endpoints); drags blocked on app-internal pages like clicks; Drag endpoints included in chrome-exclusion checks.
6. Fixture gains a slider + draggable card + drop zone (below existing elements so mcp_smoke's hardcoded Button A position is preserved); `tests/drag_probe.py` drives drag_id, page-space drag, OS drag, scroll_to, and click verify against the live GUI.
7. Docs: AGENTS.md recipes (drag tiers, scroll preference order), DESIGN.md, this file. Version 0.6.8.

## Feature: Settings → Saved links (2026-12-06)

Goal: persistent, user-saved account links (label + URL, never credentials) that any new agent session can query in one call, replacing tab-hunting. User-approved design: named **"Saved links"** inside a new **Settings** hub (not "Memory"); agent access is **read-only**; New Tab chips merge with saved links; entries store name + link only. Agent retrieves a matching link only when asked.

Acceptance:
1. Settings button in the terminal header (next to Files) opens/focuses a Settings tab.
2. Settings tab lists default services with editable URL fields plus custom entries (name + link), with save/delete.
3. Saved links persist at `%USERPROFILE%\Agent Browser\saved-links.json` (atomic writes; no credentials, ever).
4. New Tab chips merge saved links: a saved service uses the user's URL; unsaved defaults keep their home URLs; custom entries become extra chips.
5. New read-only MCP tool `browser_saved_links {query?}` returns matching (or, when no query, all) saved links; the agent can never write.
6. Agent click/type/DOM actions are refused while the active tab is an app-internal page, consistent with the credential hard block.
7. `cargo test` and `cargo build --release` pass; HARNESS.md, AGENTS.md, DESIGN.md updated.

Confirmed integration points (verified in code):
- Terminal header buttons: `assets/terminal/index.html` posts `{type:'files_toggle'}`; gui.rs maps kinds to `UserEvent::BrowserAction` handled in the page-message match (~line 2122). Add `settings_open` and `settings_save` kinds.
- Internal pages are served by the `abterm.localhost` protocol handler (gui.rs ~line 221); add `settings.html` beside `newtab.html`.
- Agent command surface: `protocol.rs` Command enum, `mcp.rs` spec tuple list + `#[tool]` fns, `control.rs` allowed-command list must include the new read-only command.
- Data injection into pages reuses the `window.__setFiles(...)` evaluate_script pattern.

Work packages (sequential, lead-implemented — tightly coupled GUI/IPC/MCP surface):
1. `src/saved_links.rs` — load/save/validate JSON at the user-profile path; defaults; unit tests (round-trip, malformed file, validation).
2. `settings.html` + GUI plumbing: Settings button, open/focus tab, save handler, tab title.
3. `newtab.html` merge with saved links via injected data.
4. `protocol.rs` + `mcp.rs` + `gui.rs`: `SavedLinks` command, `browser_saved_links` tool with optional query filter, `control.rs` allowed list.
5. Agent action block on app-internal pages (dispatch check in gui.rs, like the password hard block).
6. Docs + verification: HARNESS.md, AGENTS.md, DESIGN.md; `cargo test`; `cargo build --release`; MCP smoke test + manual GUI probe.

Risks and mitigations:
- Malformed/missing JSON → fall back to defaults, never crash (unit-tested).
- Write races between page save and MCP reads → all file I/O on the GUI event thread; atomic temp-file + rename.
- Agent bypassing read-only by clicking Save on the Settings tab → closed by work package 5.
- Privacy: no password/cookie fields exist anywhere in the feature; label + URL only; page-text tools never expose input values (existing behavior).

## Earlier status (2026-11-23)
Implemented and verified: cargo test 4/4; cargo build --release; MCP handshake with 9 tools; end-to-end click changed fixture status to BUTTON A CLICKED; typing produced HELLO in the text field; password-field click refused; viewport-only screenshots; JSONL action log. Registered in `opencode.jsonc` as `agent-browser` (restart OpenCode to load). Inline-image tool results were attempted and rejected by rmcp's `#[tool]` return-type constraints; the working String-returning tools were restored. Known limitations: no true live video stream — the agent sees discrete screenshots on demand; no navigate/create-tab tool by design.
