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
2. `browser_drag {from,to,space,steps}` — space:"screen" (default) real OS drag via enigo (focus → press → interpolated moves → release) for isTrusted-strict sites and WebGL; space:"page" synthetic pointer drag at page coords (sliders, canvas-2D).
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

## Feature: installer ships the full package + "+ Terminal" focus fix (2026-12-08)

User request: the `.exe` installer must ship the full package so a new user gets a working setup with no manual
configuration; the "+ Terminal" button must not corrupt UI state; the website must document agent harnesses.
Bundle scope confirmed by the user: **MCP servers and their models only — the agent harness (OpenCode) and LLM
weights are deliberately NOT bundled.**

### Requirements and decisions

| # | Requirement | Decision |
|---|---|---|
| R1 | Installer ships every MCP server so the app works out of the box | Bundle the `agent-browser` MCP server (the app), the `visual-observer` MCP server, and a private CPython 3.13.9 runtime + pinned wheels |
| R2 | "the models only we dont bundle the opencode with it" | OpenCode stays user-installed; no LLM weights ship. The llama.cpp runtime is kept (user supplies the `.gguf`) |
| R3 | Users must not face difficult setup/configuration | The observer runs on the bundled interpreter; the terminal puts it on PATH; `opencode-harness.cmd` explains exactly how to install the harness if missing |
| R4 | "+ Terminal" must not corrupt UI state or switch to typing mode | Fix the focus loss at its root; keep the tab strip non-textual |
| R5 | Website must explain agent harnesses and which are available | Dedicated docs section + homepage section, with a harness table verified against each project's own docs |

### Technical decisions

- **Private Python runtime.** The user chose "Bundle private Python runtime". CPython 3.13.9 embeddable (amd64) plus
  numpy 2.5.5, Pillow 13.0.0, pywin32 312, uiautomation 2.0.29, comtypes 1.5.0. Every artifact is pinned to an exact
  version and verified by SHA-256 at build time (`installer/bundle-manifest.json`), with licences recorded in
  `THIRD-PARTY-NOTICES.md` in the installed folder.
- **Bundled runtime discovery** lives in a new `src/runtime.rs` (`BundledRuntime`): it resolves
  `runtime/python/python.exe` next to the executable, falls back to the system `python` for development checkouts,
  and supplies the `PATH` entry for terminals opened by the app.
- **Embeddable-Python gotcha.** A `python313._pth` file disables the script directory and `PYTHONPATH`, so the
  observer's `observer` package was unimportable. Fixed by writing `Lib/site-packages/agent-browser-observer.pth`,
  which appends the package's parent folder relative to the interpreter, so the install folder can be moved anywhere.
- **JSONC path escaping.** The interpreter path is written with `serde_json::to_string`, so a Windows path keeps its
  backslashes without breaking the config.
- **Terminal focus root cause.** Rebuilding the tab strip removes the button the user just pressed, which drops DOM
  focus onto `<body>`: keystrokes go nowhere and a text I-beam appears over the strip. Fix = per-tab scrollback plus
  `window.__termFocus()` as the last repaint call, and `user-select: none` on the tab strip.
- **Installer scripts stay ASCII.** Windows PowerShell 5.1 parses `.ps1` as ANSI; a non-ASCII em dash broke a string
  literal. All installer scripts are now ASCII-only.

### Work packages (Lead-implemented, direct — tightly coupled GUI/MCP/packaging surface)

1. Terminal focus fix: `src/gui.rs` (`terminal_view_calls`, `repaint_terminal`, per-tab `scrollback`) +
   `assets/terminal/index.html` (`__termFocus`, `user-select: none`).
2. Bundled runtime: `src/runtime.rs`, `src/main.rs`, `src/gui.rs` (observer spawn, MCP config rewrite, terminal PATH),
   `src/terminal.rs` (`TerminalEnv`).
3. Packaging: `installer/bundle-manifest.json`, `installer/fetch-bundle.ps1`, `installer/stage.ps1`,
   `.github/workflows/release.yml`, `.gitignore`, `README.md`, `opencode-harness.cmd`.

### Delegation ledger

| Task | Specialist | Mode | Session ID | Scope | State | Result | Integration |
|---|---|---|---|---|---|---|---|
| (none) | — | Direct (Lead) | — | Terminal fix, bundled runtime, packaging, docs strings | Integrated | Verified below | In-tree, uncommitted |
| v0.7.0 release | release-manager | Background | `ses_da9a391a3ffe90s3KKkoKrUsdH` | commit, merge `origin/main`, bump to 0.7.0, push, tag, monitor CI | Done | Released | `v0.7.0` → `3f5e521`; CI and Release runs both **success** |
| v0.7.1 release | release-manager | Background | `ses_da9a391a3ffe90s3KKkoKrUsdH` | bump to 0.7.1, push `main`, tag, monitor CI | Done | Released | `v0.7.1` → `9f979f2`; CI run `48129568870` and Release run `48129661251` both **success**; asset `AgentBrowser-Setup-0.7.1.exe`, 55,113,010 bytes, SHA-256 `A2FB6BD038280BE5A2D7DF3CBB31A30B90AE8690BC1AC01ACDB4A95E55212267` |

No background assignments were made for the feature work itself: the work was a single tightly-coupled change set
across the GUI, the MCP configuration and the installer, so delegation would have added integration cost without
parallel value. Release *execution* was delegated to the release manager, because it owns the mechanics of the
commit, tag, push and CI monitoring.

### Verification (actual commands and observed results, final tree)

| Check | Command | Result |
|---|---|---|
| Unit/integration tests | `cargo test --locked` | **67 passed, 0 failed** (65 before the 0.7.1 work added two tests) |
| Release build | `cargo build --release --locked` | exit 0, **no warnings** |
| Bundle fetch + hash check | `installer/fetch-bundle.ps1` then `-VerifyOnly` | 6/6 artifacts verified against pinned SHA-256 |
| Staging + bundle probe | `installer/stage.ps1` | exit 0; 49 files + 6 bundle artifacts; `bundled runtime verified: bundled runtime OK` |
| Staged install size | measure `installer/staging` | **127.6 MB** (runtime/python 93.6 MB, runtime 117.6 MB, target 9.2 MB) across 2102 files |
| Staged-install smoke test | `ab-pkg/smoke-install.py` on the staged tree | **13/13 passed**: observer service runs on the bundled interpreter; service answers (401 = up and enforcing auth); observer MCP lists 18 tools and reaches the live service (`observer_status: monitoring`); configs point at the bundled interpreter and stay valid JSON; the browser MCP bridge answers `initialize` |
| Terminal "+ Terminal" fix | `ab-term-repro/run-verify.mjs` against `verify.html` rebuilt from the current asset | **5/5 passed** — focus stays on `TEXTAREA.xterm-helper-textarea`, keystrokes reach terminal 2, terminal 1 scrollback is restored, a third terminal can be created, no page errors |
| Driver still detects the bug | same driver against the pre-fix Rust call sequence | **2 checks fail as expected** (`active=BODY`, keystrokes lost) — proves the test discriminates fixed from broken |
| Global MCP config uses the bundled interpreter | `cargo test` unit tests | `the_global_config_uses_the_bundled_interpreter`, `the_global_config_falls_back_to_the_system_python`, `the_global_config_keeps_the_users_own_settings` all pass |
| **The published 0.7.0 installer works** | `ab-pkg/smoke-published-install.py` on the downloaded release asset, installed for real | **18/18 passed** — see "Known limitations / not done" below |

### Known limitations / not done

- ~~**No version bump, commit, push, tag or release.**~~ **Superseded:** the user authorized a bump and push
  and confirmed **0.7.0 / full release**. The release manager committed the work, merged `origin/main`, bumped
  `Cargo.toml` and `Cargo.lock` to 0.7.0, fast-forwarded `main`, tagged `v0.7.0`, and the tag-triggered CI
  published `AgentBrowser-Setup-0.7.0.exe` (54,718,046 bytes,
  SHA-256 `7D3F34283175B52E5DDD498F21B8304D83ED87D8416A4A0E7CF2CB301F4CB546`). Both the CI run and the
  release run concluded **success**.
- ~~**The installer `.exe` was not produced here.**~~ **Superseded:** it was produced by the release CI, and
  the Lead then installed that exact published binary into a throwaway directory and verified the whole
  package end to end — **18/18 passed** (`ab-pkg/smoke-published-install.py`): the app runs from the install
  directory, the observer service runs on the **bundled** interpreter and answers on its port (HTTP 401 = up
  and enforcing auth), the observer MCP lists 18 tools and reaches the live service
  (`observer_status: monitoring`), the installed `opencode.jsonc` points at the bundled interpreter and stays
  valid JSON, the browser MCP answers `initialize`, the llama.cpp archive matches its recorded SHA-256, and
  the installed tree is 127.6 MB.
- The website now points at the **GitHub release asset** rather than hosting the installer itself, because
  the Vercel project runs on the Hobby plan with a 100 MB static-upload limit and large binaries in the
  repository also risked serving a build that differed from the published one.

## Feature: window identity, saved-links banner, and secret hygiene (2026-12-09)

### Why this work exists

The **0.7.0 release shipped** (`v0.7.0`, tag commit `3f5e521`). After it went out, the Lead audited the
repository and the published release and found three real defects that the release did not contain:

1. **The window showed a generic icon.** The taskbar and Alt+Tab list showed a placeholder instead of the
   app's own logo. The cause was that the process never claimed an explicit Windows identity, so Windows
   grouped the window under whatever process launched it.
2. **The saved-links confirmation silently did nothing.** `src/gui.rs` calls `window.__setSaveBanner(...)`
   when a link is stored, but `assets/terminal/settings.html` never defined that function. The call was
   guarded, so nothing threw — the confirmation just never appeared.
3. **The observer's API token directory was committable.** The Visual Observer writes its consent record,
   API token and database to `visual-observer/data/`. The repository's `.gitignore` covered `/data/` at the
   root but not that path, so a token could have been committed by accident. (`installer/stage.ps1` already
   excluded these files from the staged tree, so the shipped installer was never affected.)

### Changes

| Path | Change |
|---|---|
| `src/gui.rs` | `apply_app_identity()` now checks the HRESULT and reads the identity back so it can be proven; the icon decode moved into `decode_icon_rgba` so it is testable; two unit tests added |
| `Cargo.toml` | `windows-sys` gains `Win32_System_Com` (needed to free the identity string the shell allocates) |
| `.gitignore` | ignore `/visual-observer/data/` and Python bytecode |

The window identity and the window icon were already present in the cherry-picked commit `eb836d2`; this
change makes them verifiable and adds the secret-hygiene fix.

### Verification

| Check | How | Result |
|---|---|---|
| Unit tests | `cargo test --locked` | **67 passed, 0 failed** (was 65; two new) |
| Release build | `cargo build --release --locked` | exit 0, **no warnings** |
| The icon decodes | `the_bundled_app_icon_decodes_to_rgba` | the real `assets/app.ico` decodes to RGBA pixels matching its reported dimensions, and is not fully transparent |
| The identity is claimed | `the_process_claims_an_explicit_app_user_model_id` | the process reads back `Shuash11.AgentBrowser` from Windows |
| The icon really shows | `ab-term-repro/capture-window-printwindow.py` on the built binary | the title bar shows the app's blue-ring icon |
| **The fix is real** | the same capture against a binary built from `origin/main` | the pre-fix build shows a **generic green/white placeholder**; the fixed build shows the app icon — the two are visually distinct |
| The banner appears | `ab-term-repro/verify-save-banner.mjs` against the real `settings.html` | **8/8 passed**: the function exists, the banner is hidden at first, appears with the confirmation text on a successful save, switches to the error state on a failure, and hides again on an empty message |
| **The test discriminates** | the same driver against `origin/main`'s `settings.html` | **0/8 passed** — so the 8/8 above is meaningful, not vacuous |
| The token dir is ignored | `git check-ignore -v` | `visual-observer/data/api-token.txt`, `consent.json`, `observer.db` and `__pycache__/*.pyc` are all ignored; nothing under that path is tracked |

### Known limitations

- The identity and icon are set **once, at startup**. If Windows ever refuses the identity, the app still
  runs with the system default icon rather than failing.
- The icon is loaded from `assets/app.ico` beside the executable. If that file is missing the app falls back
  to the system default, exactly as before.

---

## Fix: release notes now describe the release that shipped (2026-12-09)

### The defect

The GitHub release notes were a **fixed string inside `.github/workflows/release.yml`**. Every release therefore
published the same text. `v0.7.1` shipped the taskbar-icon and saved-links-banner fixes but its notes described
the harness-identity feature from an earlier release. The notes were wrong about the release, not merely
incomplete.

### The fix

`scripts/release-notes.ps1` builds the notes from the commits between the previous tag and the tag being
released, so the published notes always describe what actually shipped. The stable section about the installer's
contents is appended, because that does not change from release to release. The workflow calls the script and
passes the result to `gh release create --notes-file`.

### Verification

| Check | How | Result |
|---|---|---|
| The script is ASCII only | byte scan | 0 non-ASCII bytes — Windows PowerShell 5.1 reads `.ps1` as ANSI, and a non-ASCII character inside a string literal corrupts the line it sits on |
| It produces the right notes for v0.7.1 | `scripts/release-notes.ps1 -Tag v0.7.1` | the changelog names the three real commits and omits the `chore(release):` version bump |
| The notes file is clean | byte scan | UTF-8, **no BOM** (a BOM would show as an invisible character at the start of the notes) |
| A first-ever release does not crash | a temporary tag on the root commit | falls back to "no previous tag found" and lists the commits up to that tag; the temporary tag was removed afterwards |
| A native command failing does not abort the script | `git describe` against a non-existent tag | git is called through a helper that checks the exit code, because `$ErrorActionPreference = "Stop"` turns a native command's stderr into a terminating error |
| The workflow still parses | YAML parse | 6 steps, the release step reads the notes file and fails loudly if it is missing |
| The generated notes are not committed | `git check-ignore -v release-notes.md` | ignored; the CI run writes them to `$env:RUNNER_TEMP` instead |
| The published notes are now correct | `gh release view v0.7.1` / `v0.7.0` | both releases now describe their own changes |

### What was applied to the already-published releases

`v0.7.1` and `v0.7.0` were corrected in place with `gh release edit --notes-file`. The tags, the assets, the
digests, the publish dates and the "Latest" flag were **not** touched: the v0.7.1 asset is still 55,113,010 bytes
with SHA-256 `A2FB6BD03828...212267`, and `v0.7.1` is still what `/releases/latest` returns, so the app's
self-updater still offers the right download.

For `v0.7.0` one line was added by hand: commit `09bb0cd` ("feat(installer): ship the full package...") also
carried the "+ Terminal" focus fix, so the commit message alone does not name it. The fix is verifiably in the
`v0.7.0` tag (`assets/terminal/index.html` defines `window.__termFocus` there), so the published notes say so.

### Known limitation

Commit messages are the source of truth for the generated changelog, so a commit that bundles several changes is
described only by its own message. This is visible in `v0.7.0` and is why that release's notes were corrected by
hand. From here on, a commit that changes more than one user-visible thing should say so in its message.

---

## Earlier status (2026-11-23)
Implemented and verified: cargo test 4/4; cargo build --release; MCP handshake with 9 tools; end-to-end click changed fixture status to BUTTON A CLICKED; typing produced HELLO in the text field; password-field click refused; viewport-only screenshots; JSONL action log. Registered in `opencode.jsonc` as `agent-browser` (restart OpenCode to load). Inline-image tool results were attempted and rejected by rmcp's `#[tool]` return-type constraints; the working String-returning tools were restored. Known limitations: no true live video stream — the agent sees discrete screenshots on demand; no navigate/create-tab tool by design.
