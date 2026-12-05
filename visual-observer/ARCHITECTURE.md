# Visual Observer — Architecture

**Status:** implemented local MVP; see `README.md` and `Plan.md` for current behavior and active improvements.

## 1. Purpose

Visual Observer is a local, independent background service that gives other agents **visual awareness of the Windows desktop** without requiring them to request a screenshot for every question.

It is a perception and memory subsystem, not a chatbot, not an LLM, and not an action controller.

Pipeline:

> **SEE → DETECT → TRACK → RECORD → RESPOND**

- An external LLM reasons and decides.
- The observer sees, detects, tracks, records, and answers observation requests.
- A separate action controller (Agent Browser) performs clicks and typing.

### Non-goals for MVP

- No LLM, VLM, OCR engine, object detector, or vision model in the runtime path.
- No mouse or keyboard actions of any kind.
- No automatic semantic interpretation beyond what a detection source actually reports.
- No multi-monitor, remote observation, streaming models, OCR, VLM, or image-model analysis.
- Browser DOM text/control metadata is read only from Agent Browser's active tab; background tab contents are not read.
- No screenshot retention by default.

## 2. Boundary with Agent Browser

The repository already contains `tools/agent-browser`, which has exact DOM perception for its own WebView2 tabs (`browser_layout`, `browser_page_text`) and is the only component allowed to act.

| Concern | Visual Observer | Agent Browser |
|---|---|---|
| Screen capture | Full desktop / configured regions | Page viewport only, on request |
| Page DOM elements | Active-tab text and safe controls in a separate live-only snapshot | Authoritative source (`browser_layout` / page snapshot) |
| Element IDs | Window-scoped UIA runtime IDs; never `eN` from another system | `eN` layout IDs |
| Clicking / typing | **Never** | Only this component acts |
| Event notifications | SSE to any subscribed local client | MCP tool replies |
| State ownership | Desktop-level state | Per-tab browser state |

Rules:

1. The observer must not claim that a desktop-level element is the same as a browser layout element.
2. Active-tab DOM controls use `source: "agent_browser_dom"` and are kept separate from UIA observations.
3. If both systems report an element at the same bounds, the observer records both observations separately and does not merge them.
4. Browser page text and DOM controls stay in live memory only; persistent history remains UIA-name/event history.

## 3. Component Architecture

```mermaid
flowchart TD
    A[Screen Capture Service] -->|raw frame + timestamp| B[Change Detector]
    B -->|visual region events only| H[(SQLite metadata/events)]
    C[Scheduled UIA scan<br/>visible non-excluded windows] --> D[Desktop state]
    E[Active-tab page snapshot<br/>bounded local MCP bridge] --> F[Live browser state]
    D --> G[Observer API / MCP]
    F --> G
    D --> H
    H --> I[History / Search]
    H --> J[Event Bus / SSE]
    G --> K[Current state / action plan]
    L[Consent + Privacy Controller] --> A
    L --> C
    L --> E
    L --> G
```

### Component responsibilities

| Component | Responsibility |
|---|---|
| Screen Capture Service | Capture desktop/region frames at configurable intervals; pause/resume; never capture when consent is off |
| Change Detector | NumPy pixel difference; emits change/no-change and changed bounding region |
| UIA Perception | Periodically enumerate eligible windows and accessible controls; scope IDs by native window; redact password controls |
| Active-tab Page Source | Read visible text, safe control metadata, and tab metadata from the active Agent Browser tab; never switches tabs |
| State Tracker | Builds/updates the current environment state with timestamps, source, and freshness |
| Memory | SQLite event log, observation history, element snapshots, optional image references |
| Observer API | Local authenticated HTTP API + SSE event stream |
| Consent & Privacy Controller | Consent, pause/stop, exclusions, password-field protection, retention policy |
| Status Monitor | CPU, memory, capture rate, last observation time, queue depth, processing health |

## 4. Data Flow

```mermaid
sequenceDiagram
    participant C as Screen Capture
    participant D as Pixel Change Detector
    participant U as Scheduled UIA Scan
    participant P as Active-tab Page Source
    participant S as Live State
    participant DB as SQLite
    participant B as Event Bus
    participant API as Observer API
    participant M as Configured OpenCode Provider

    C->>D: sampled frame
    D->>DB: visual-region metadata only when pixels change
    U->>U: scan visible, non-excluded windows on interval
    U->>S: window-scoped UIA elements + freshness
    P->>P: read active tab only; never focus or switch tabs
    P->>S: text, safe controls, tab metadata (live memory)
    S->>DB: UIA history + sanitized event metadata
    S->>B: page-change counts/timestamps only
    M->>API: get_current_state / get_page_text
    API->>S: check consent, pause, and foreground exclusions
    API-->>M: active-tab snapshot + UIA state
```

### Observation lifecycle

1. **Capture** — frame obtains `captured_at`.
2. **Detect change** — pixel diff emits compact region evidence; it does not gate text/UIA refreshes.
3. **Perceive** — scheduled UIA scans enumerate all eligible windows; the active-tab bridge returns visible page text, safe control metadata, and tab metadata.
4. **Normalize** — each element is stored with its own timestamp; no coordinate is promoted without a fresh observation.
5. **Track** — elements are keyed by process/window identity plus UIA runtime ID (with a path fallback). Missing elements are marked absent after their retention interval, not reused across windows.
6. **Record** — UIA names and sanitized event metadata are written to SQLite with monotonic event IDs. Browser text, DOM labels, and full URLs are not persisted.
7. **Publish** — events are pushed to SSE subscribers with event ID, type, timestamp, and payload.
8. **Expire** — live elements become stale after `element_ttl_ms`; consumers must check `freshness`.

### Freshness rules

- `fresh`: observed within `fresh_window_ms` (default 1500) and still present.
- `stale`: older than fresh window but present in the latest observation.
- `absent`: not seen in the latest observation; coordinates must not be used for action.
- Never return stale coordinates for `get_element_location` without marking them stale and including the observation timestamp.

### Confidence rule

Deterministic sources such as UI Automation return facts, not probabilities. Their records use `confidence: null`. Only statistical detectors (future OCR/object detection) may provide a confidence value, with the detector name recorded.

## 5. State Schema

Illustrative `get_current_state` response:

```json
{
  "observation_timestamp": "2026-11-29T10:15:32.481Z",
  "active_application": "Agent Browser",
  "screen_resolution": { "width": 1920, "height": 1080 },
  "capture_region": [0, 0, 1920, 1080],
  "visible_elements": [
    {
      "element_id": "uia:button:Continue",
      "type": "button",
      "text": "Continue",
      "bounds": [750, 400, 920, 460],
      "source": "uia",
      "observed_at": "2026-11-29T10:15:32.470Z",
      "freshness": "fresh",
      "confidence": null
    }
  ],
  "visible_text": ["Continue", "Sign in"],
  "stale_element_count": 0,
  "observer_status": "monitoring"
}
```

Text values from password controls are never included; only a redacted marker such as `"[password field]"` may appear in element names.

## 6. Database Schema (SQLite)

```sql
PRAGMA journal_mode = WAL;
PRAGMA foreign_keys = ON;

CREATE TABLE IF NOT EXISTS observations (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    captured_at TEXT NOT NULL,
    processed_at TEXT NOT NULL,
    changed INTEGER NOT NULL,
    changed_region TEXT,
    frame_ref TEXT,
    active_application TEXT,
    screen_width INTEGER NOT NULL,
    screen_height INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS elements (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    observation_id INTEGER NOT NULL REFERENCES observations(id) ON DELETE CASCADE,
    element_key TEXT NOT NULL,
    element_type TEXT,
    name TEXT,
    bounds_x INTEGER NOT NULL,
    bounds_y INTEGER NOT NULL,
    bounds_w INTEGER NOT NULL,
    bounds_h INTEGER NOT NULL,
    source TEXT NOT NULL,
    observed_at TEXT NOT NULL,
    freshness TEXT NOT NULL CHECK (freshness IN ('fresh','stale','absent')),
    confidence REAL,
    redacted INTEGER NOT NULL DEFAULT 0
);

CREATE INDEX IF NOT EXISTS idx_elements_key_time ON elements(element_key, observed_at);
CREATE INDEX IF NOT EXISTS idx_elements_observation ON elements(observation_id);

CREATE TABLE IF NOT EXISTS events (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    event_type TEXT NOT NULL,
    created_at TEXT NOT NULL,
    observation_id INTEGER REFERENCES observations(id) ON DELETE SET NULL,
    element_key TEXT,
    payload TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_events_type_time ON events(event_type, id);

CREATE TABLE IF NOT EXISTS snapshots (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    file_path TEXT NOT NULL UNIQUE,
    created_at TEXT NOT NULL,
    bytes INTEGER NOT NULL,
    reason TEXT
);

CREATE TABLE IF NOT EXISTS subscriptions (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    client_id TEXT NOT NULL,
    condition TEXT NOT NULL,
    created_at TEXT NOT NULL,
    last_event_id INTEGER NOT NULL DEFAULT 0
);
```

Retention (bounded, auto-pruned on every write):

- `observations`: max 500 rows or 1 day, whichever comes first.
- `events`: max 1000 rows or 2 days.
- `elements`: max 10,000 rows; cascades with deleted observations.
- Oldest rows are deleted first; VACUUM runs after large deletes.
- Storage stats (size, counts, prune count, limits) appear in `get_observer_status`.
- SSE clients reconnecting with a pruned event ID receive a `resync` event.
- `snapshots`: disabled by default; when enabled, bounded by count and age.
- `delete_visual_data` removes snapshots and, optionally, observations/events.

## 7. Observer API

Base URL: `http://127.0.0.1:<port>/v1`. Loopback only. Every request requires `Authorization: Bearer <token>`.

Generic operation endpoint:

`POST /operations`

```json
{ "operation": "get_current_state" }
```

Example response:

```json
{
  "ok": true,
  "timestamp": "2026-11-29T10:15:32.481Z",
  "data": { "...": "..." }
}
```

### Operations

| Operation | Parameters | Returns |
|---|---|---|
| `get_current_state` | — | Latest state, timestamps, freshness |
| `get_recent_events` | `limit`, `after_event_id`, `type` | Events with IDs and timestamps |
| `search_history` | `start`, `end`, `text`, `limit` | Matching observations/events |
| `get_element_location` | `element_id` or `text` | Current bounds + freshness + observation timestamp |
| `get_visual_snapshot` | `reason` (optional) | Image reference or path; disabled by default unless capture allowed |
| `subscribe_event` | `condition` | `subscription_id` and SSE URL |
| `unsubscribe_event` | `subscription_id` | acknowledgement |
| `get_observer_status` | — | monitoring state, CPU%, RSS, last observation, queue depths |

Example subscription:

```json
{
  "operation": "subscribe_event",
  "condition": { "type": "element_appeared", "text": "Continue" }
}
```

### SSE stream

`GET /events?subscription_id=<id>&after=<event_id>`

- Replay missed events using `after`.
- Event frame: `id: <event_id>`, `event: <type>`, `data: <json>`.
- Heartbeat comment every 15 seconds.
- Bounded per-client queue (default 256); slow clients are disconnected and may reconnect with `after`.
- Client cleanup on disconnect; subscriptions expire after configurable idle timeout.

## 8. Privacy and Security

- Monitoring requires explicit user consent; consent is stored locally and revocable.
- A visible status indicator (tray icon / small overlay) shows monitoring state.
- `pause`, `resume`, and `stop` operations are always available.
- Application exclusions and region exclusions are configured before capture.
- The harness terminal panel is excluded by default to protect secrets.
- Password controls are excluded: names are redacted, values never read or stored.
- Screenshots are not retained by default; `get_visual_snapshot` is opt-in and consent-gated.
- API binds only to `127.0.0.1`; token required; no CORS by default.
- All stored visual data is deletable via `DELETE /v1/visual-data`.

## 9. Dependency Choices

| Dependency | Use | Reason |
|---|---|---|
| Python 3.12 venv | Runtime | Already present in project |
| Pillow (`PIL.ImageGrab`) | Screen capture | Windows-native, installed |
| NumPy | Frame diff | Installed; sufficient for change detection |
| sqlite3 | Memory | Standard library |
| win32gui | Window enumeration / exclusion | Installed |
| stdlib `http.server` / `ThreadingHTTPServer` | API + SSE | Avoids FastAPI dependency |
| `uiautomation` or `pywinauto` (one small install) | UIA perception | Deterministic accessible elements; no OCR needed |
| uvicorn | Optional ASGI host | Installed; unused unless API needs it |

Explicitly excluded from MVP: OpenCV, Tesseract, FastAPI, WebSockets library, psutil, OCR/object detection/VLM packages.

Rationale: start with the smallest dependency set that satisfies the pipeline; add components only behind the perception interface when a benchmark shows a need.

## 10. Resource Management

- Default sampling: 1 FPS, configurable within 0.3–2 FPS. No 30 FPS target.
- Adaptive sampling: reduce interval when no change; increase briefly after a change.
- Pixel diff emits visual-region evidence only; it does not gate periodic UIA/page refreshes.
- UIA traversal is bounded by configured exclusions, a shared visited-node budget, and a time budget; incomplete scans report an error.
- Active-tab text/control refresh and full-window UIA refresh use separate configurable low-frequency intervals.
- Page bridge subprocesses use a real timeout and are reaped after success or failure.
- Per-client SSE queues are bounded; slow clients are dropped.
- Memory usage, CPU usage, queue depth, and processing duration are recorded in status.
- Retention windows and snapshot caps prevent unbounded storage.
- If processing exceeds the sample interval, frames are skipped, never queued indefinitely.

No FPS or memory figure is promised until benchmarked on the target Ryzen 5 / 8 GB machine.

## 11. Failure Handling

| Failure | Behaviour |
|---|---|
| Capture failure | Record error in status, retry with backoff, keep last state marked stale |
| UIA unavailable or traversal fails | Mark the desktop scan incomplete, include a bounded error type in state, and continue the next scheduled cycle |
| Database locked / write failure | Record an error through status; the scheduled cycle catches the exception and continues on the next interval |
| Slow SSE client | Disconnect after bounded queue; client reconnects with event ID |
| Consent revoked | Stop observer reads, clear live browser and UIA state/cache, mark observer `awaiting_consent`; keep persisted history only per retention policy |
| Excluded window foregrounded | Skip capture/UIA/page reads and clear live browser and UIA state/cache |
| API token invalid | Reject with 401; no state exposure |
| Observer restart | Start with empty live context and repopulate it after the first successful scheduled observation |

## 12. Testing Strategy

1. **Unit** — change-detection threshold, freshness transitions, schema serialization, event ID ordering, exclusion matching.
2. **Integration** — capture → diff → UIA → state → SQLite → API; multiple HTTP clients; SSE replay after reconnect.
3. **Privacy** — password field never appears with value; excluded app/region never captured; no snapshot written by default; visual-data deletion works.
4. **Resource** — 30-minute run with CPU/RSS sampling; adaptive sampling under static and changing screens; slow SSE client backpressure.
5. **Reliability** — restart recovery, consent revocation mid-run, UIA failure simulation, database failure simulation.
6. **Accuracy** — compare UIA bounds against known desktop coordinates; verify no stale coordinates are returned as fresh.

Acceptance for MVP: all above pass on Windows 11, Ryzen 5, 8 GB, with measured (not promised) CPU/memory/FPS figures recorded in the final report.

## 13. Future Extensions (not in MVP)

- OCR perception module behind the same interface.
- Object detector / GUI grounding model for canvas and native surfaces.
- Multiple monitors, remote observation, persistent object identities.
- Integration with different LLM providers via MCP or documented HTTP API.
- Separate action-controller service (Agent Browser already fills this role).

## 14. Development Sequence

1. Capture + consent + status.
2. Change detection.
3. UIA perception + state schema.
4. SQLite observations/events.
5. HTTP API (`get_current_state`, `get_recent_events`, `get_observer_status`).
6. SSE subscriptions with event IDs and reconnection.
7. Historical search + snapshot opt-in + deletion.
8. Resource monitoring + benchmarks.
9. Documentation: README.md, API_DOCUMENTATION.md, INSTALLATION.md, CONFIGURATION.md.

This document began as a staged design. The current implemented behavior and verification status are maintained in `README.md`, `CONFIGURATION.md`, `API_DOCUMENTATION.md`, and the repository `Plan.md`.
