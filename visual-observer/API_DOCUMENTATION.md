# Visual Observer API

Base: `http://127.0.0.1:<api_port>/v1` (default port 18765). Loopback only.

## Authentication

Every request except `/v1/health` requires a bearer token from `data/api-token.txt`:

```
Authorization: Bearer <token>
```

SSE clients pass the token as a query parameter (`?token=<token>`).

## POST /v1/operations

Request body:

```json
{ "operation": "get_current_state", "params": {} }
```

Response:

```json
{ "ok": true, "timestamp": "...", "data": { } }
```

### Operations

| Operation | Params | Notes |
|---|---|---|
| `get_current_state` | — | Latest desktop UIA state plus active-tab browser snapshot with freshness |
| `get_recent_events` | `limit`, `after_event_id`, `type` | Events have monotonic IDs |
| `search_history` | `start`, `end`, `text`, `limit` | ISO timestamps |
| `get_element_location` | `element_id` or `text` | Never returns stale coordinates without marking them stale |
| `get_visual_snapshot` | `reason` | Disabled by default |
| `subscribe_event` | `condition` | Returns `subscription_id` and `sse_path` |
| `unsubscribe_event` | `subscription_id` | Removes subscription |
| `get_observer_status` | — | State, CPU, RSS, frames, last observation |
| `get_consent_status` | — | Consent record |
| `pause` / `resume` | — | Pause/resume observation; pause clears live browser and UIA state |
| `self_test` | — | One in-memory capture; no disk write |
| `get_inputs` | — | Locate UIA and active-tab DOM input fields by safe labels only; values are never read |
| `get_visual_regions` | `limit` | Recent canvas/image region changes with visual signatures |
| `get_page_text` | — | Active-tab text (visible editable drafts may appear), safe controls and tab metadata; never switches tabs or reads field values |
| `get_actionable_elements` | — | Fresh UIA and active-tab DOM controls with the correct suggested tool |
| `plan_action` | `goal`, `kind?` | One-call verified action plan (never clicks). MCP tool refreshes observation first unless `refresh:false` |
| `wait_for_event` | `condition`, `timeout_ms` | Block until a matching event occurs |
| `mark_action_baseline` | `region` | Consent/pause/exclusion-gated baseline; blocked calls do not advance it |
| `verify_action` | `region`, `timeout_ms` | Consent/pause/exclusion-gated check that a screen region changed |
| `delete_visual_data` | `include_events` | Deletes snapshots and observations |

### Example: current state

```json
{
  "operation": "get_current_state"
}
```

```json
{
  "ok": true,
  "timestamp": "2026-11-29T10:15:32.481Z",
  "data": {
    "observation_timestamp": "2026-11-29T10:15:32.470Z",
    "active_application": "Agent Browser",
    "screen_resolution": { "width": 1680, "height": 1050 },
    "visible_elements": [
      {
        "element_id": "uia:Button:Continue",
        "type": "ButtonControl",
        "text": "Continue",
        "bounds": [750, 400, 920, 460],
        "source": "uia",
        "observed_at": "2026-11-29T10:15:32.470Z",
        "freshness": "fresh",
        "confidence": null
      }
    ]
  }
}
```

### Example: subscription

```json
{ "operation": "subscribe_event", "params": { "condition": { "type": "element_appeared", "text": "Continue" } } }
```

Response data includes `subscription_id`. Connect:

```
GET /v1/events?subscription_id=<id>&after=<last_event_id>&token=<token>
```

## GET /v1/events (SSE)

- Replays persisted events after `after` that match the condition.
- Live events: `id: <n>`, `event: <type>`, `data: <json>`.
- Heartbeat comment every 15 seconds.
- Bounded per-client queue (default 256). Slow clients are dropped and can reconnect using the last event ID.
- Subscription cleanup on disconnect.

## GET /v1/health

Unauthenticated liveness check: `{ "ok": true, "timestamp": "..." }`.

## Observation → action contract

The observer never acts. It supplies evidence only:

- Use `get_inputs` when you need to type into a field; it returns accessible text inputs with coordinates and redaction status.
- For a one-call plan, use `observer_plan_action {"goal":"click Continue"}`. It refreshes observation by default and returns `{tool, args, freshness, verified_region, score, ambiguous, alternatives}`; the plan is evidence only — the observer never executes it. It refuses stale or redacted targets. Candidates are ranked by a weighted scorer (label whole-word/phrase matches beat id and substring matches); when the runner-up scores within 1 point of the winner the plan carries `ambiguous: true`, a `warning`, and up to two runner-ups in `alternatives` — check the target text before acting on an ambiguous plan.
- Use `get_actionable_elements` for **fresh** desktop elements. Each includes `x`, `y` (bounds centre), `source`, `observed_at`, and `suggested_tool`. UIA and DOM entries for the same control (same text, centres within 4px) are returned once, preferring the DOM entry; the count removed is reported as `duplicates_removed`.
- For `source: "uia"`, use Agent Browser's `browser_click {x,y}` — UIA IDs are not browser DOM IDs.
- For `source: "agent_browser_dom"`, use `browser_click_id` with the harness layout ID.
- Reject any observation whose `freshness` is not `fresh`.
- Call `mark_action_baseline {"region":[x,y,w,h]}` before the action, then `verify_action {"region":[x,y,w,h]}` after. Both require observation permission; the response includes changed-pixel ratio and mean delta. If `changed_ratio` is ~0, do not assume success.
- For event-driven flows, call `wait_for_event` with a condition (for example `{"type":"element_appeared","text":"Continue"}`) and act only on the returned event.

## Errors

| Code | Meaning |
|---|---|
| 400 | Invalid JSON or request size |
| 401 | Missing/invalid token |
| 404 | Unknown operation/path/subscription |

All errors include `ok: false`, `error`, and `timestamp`.
