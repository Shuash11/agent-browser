# Configuration

Edit `data/config.json` (created on first use if you add it). Unknown keys are ignored; invalid values fall back to defaults.

| Key | Default | Meaning |
|---|---|---|
| `sample_fps` | `1.0` | Baseline capture rate; MVP range 0.3–2.0 |
| `min_sample_fps` | `0.3` | Rate after 5 seconds with no change |
| `max_sample_fps` | `2.0` | Upper bound |
| `change_threshold` | `0.02` | Mean pixel-delta threshold (normalized) |
| `changed_pixel_ratio` | `0.002` | Fraction of changed pixels that emits a visual-region event; UIA/page refresh cadence is independent |
| `region` | `null` | `[x,y,w,h]` capture region; `null` = full screen |
| `excluded_apps` | `["cmd.exe - opencode", "password manager", "keepass", "1password"]` | Foreground apps that skip capture; matching UIA windows are also excluded |
| `excluded_regions` | `[[0,0,520,1100]]` | Regions blacked out before processing |
| `element_ttl_ms` | `1500` | Age after which a missing element is removed |
| `fresh_window_ms` | `1500` | Age threshold for `fresh` vs `stale` |
| `perception_cache_ttl_s` | `12.0` | Per-window UIA cache lifetime |
| `retain_observations_days` | `1` | Observation age limit |
| `retain_events_days` | `2` | Event age limit |
| `max_observations` | `500` | Max observation rows |
| `max_events` | `1000` | Max event rows |
| `max_element_rows` | `10000` | Max element rows |
| `retain_snapshots` | `false` | Screenshot retention (off by default) |
| `max_snapshots` | `50` | Snapshot cap if enabled |
| `api_port` | `18765` | Loopback API port |
| `sse_queue_size` | `256` | Max queued events per client |
| `heartbeat_seconds` | `15` | SSE heartbeat interval |
| `visible_indicator` | `true` | Show monitoring status window |
| `api_enabled` | `true` | Start the local API |
| `capture_page_text_on_change` | `true` | Periodically refresh the active browser tab snapshot; browser text/DOM labels are not stored in SQLite |
| `browser_snapshot_interval_s` | `2.0` | Active-tab text/control refresh interval (clamped to 0.5–60 seconds) |
| `desktop_perception_interval_s` | `5.0` | Full visible-window UIA refresh interval (clamped to 1–120 seconds) |
| `browser_snapshot_timeout_s` | `8.0` | Maximum time for one local Agent Browser MCP snapshot subprocess (clamped to 1–30 seconds) |
| `max_page_text_chars` | `200000` | Maximum page-text characters held/returned in the live snapshot (clamped to 1,000–2,000,000) |

Example:

```json
{
  "sample_fps": 1.5,
  "excluded_apps": ["Password Manager", "Agent Browser shell"],
  "excluded_regions": [[0, 0, 500, 1000]],
  "retain_events_days": 14
}
```

## Default exclusions in this project

The built-in defaults exclude `cmd.exe - opencode`, password managers, and a left-side region `[0,0,520,1100]` covering the harness terminal panel. Add any other credential tools to `excluded_apps`; exclusions apply to both screen capture and UIA traversal.

Password controls are always redacted by UIA regardless of configuration. Browser DOM control names use accessible labels and never read field values; visible editable drafts may appear in page text by user choice.
