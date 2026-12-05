"""SQLite observation/event memory. No visual data is stored by default."""

from __future__ import annotations

import json
import re
import sqlite3
from contextlib import closing
from pathlib import Path
from typing import Any

from .config import ObserverConfig
from .consent import utc_now
from .perception import ElementObservation

_URL_IN_HISTORY = re.compile(
    r"\b(?:[a-z][a-z0-9+.-]*://|www\.)[^\s<>\"']+",
    re.IGNORECASE,
)


def _sanitize_history_value(value: Any) -> Any:
    """Redact URL strings at the persistence boundary, preserving other UIA names."""
    if isinstance(value, str):
        return _URL_IN_HISTORY.sub("[URL]", value)
    if isinstance(value, dict):
        return {
            _sanitize_history_value(key): _sanitize_history_value(item)
            for key, item in value.items()
        }
    if isinstance(value, list):
        return [_sanitize_history_value(item) for item in value]
    if isinstance(value, tuple):
        return tuple(_sanitize_history_value(item) for item in value)
    return value


class MemoryStore:
    def __init__(self, config: ObserverConfig):
        self.config = config
        config.ensure_dirs()
        self.prune_count = 0
        self.last_prune_at: str | None = None
        self._init_db()

    def _connect(self) -> sqlite3.Connection:
        conn = sqlite3.connect(str(self.config.db_file), timeout=5)
        conn.row_factory = sqlite3.Row
        conn.execute("PRAGMA journal_mode=WAL")
        conn.execute("PRAGMA foreign_keys=ON")
        return conn

    def _init_db(self) -> None:
        with closing(self._connect()) as conn:
            conn.executescript(
                """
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
                    freshness TEXT NOT NULL,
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
                """
            )
            conn.commit()

    def record(
        self,
        captured_at: str,
        processed_at: str,
        changed: bool,
        changed_region: list[int] | None,
        active_app: str | None,
        screen: dict[str, int],
        elements: list[ElementObservation],
        events: list[dict[str, Any]],
    ) -> list[int]:
        event_ids: list[int] = []
        with closing(self._connect()) as conn:
            cur = conn.execute(
                """INSERT INTO observations
                   (captured_at, processed_at, changed, changed_region, frame_ref,
                    active_application, screen_width, screen_height)
                   VALUES (?,?,?,?,?,?,?,?)""",
                (captured_at, processed_at, int(changed),
                  json.dumps(changed_region) if changed_region else None, None,
                  _sanitize_history_value(active_app),
                  screen.get("width", 0), screen.get("height", 0)),
            )
            observation_id = int(cur.lastrowid)
            conn.executemany(
                """INSERT INTO elements
                   (observation_id, element_key, element_type, name, bounds_x, bounds_y,
                    bounds_w, bounds_h, source, observed_at, freshness, confidence, redacted)
                   VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?)""",
                [
                    (observation_id, _sanitize_history_value(e.element_key),
                     e.element_type, _sanitize_history_value(e.name),
                     e.bounds[0], e.bounds[1], e.bounds[2], e.bounds[3],
                     e.source, e.observed_at, "fresh", e.confidence, int(e.redacted))
                    for e in elements
                ],
            )
            for event in events:
                stored_event = _sanitize_history_value(event)
                cur = conn.execute(
                    """INSERT INTO events
                       (event_type, created_at, observation_id, element_key, payload)
                       VALUES (?,?,?,?,?)""",
                    (stored_event["type"], stored_event["timestamp"], observation_id,
                     stored_event.get("element_key"), json.dumps(stored_event)),
                )
                event_ids.append(int(cur.lastrowid))
            conn.commit()
        self._prune()
        return event_ids

    def _prune(self) -> None:
        with closing(self._connect()) as conn:
            before = conn.total_changes
            conn.execute(
                "DELETE FROM observations WHERE captured_at < datetime('now', ?)",
                (f"-{self.config.retain_observations_days} days",),
            )
            conn.execute(
                "DELETE FROM observations WHERE id NOT IN "
                "(SELECT id FROM observations ORDER BY id DESC LIMIT ?)",
                (self.config.max_observations,),
            )
            conn.execute(
                "DELETE FROM events WHERE created_at < datetime('now', ?)",
                (f"-{self.config.retain_events_days} days",),
            )
            conn.execute(
                "DELETE FROM events WHERE id NOT IN "
                "(SELECT id FROM events ORDER BY id DESC LIMIT ?)",
                (self.config.max_events,),
            )
            conn.execute(
                "DELETE FROM elements WHERE id NOT IN "
                "(SELECT id FROM elements ORDER BY id DESC LIMIT ?)",
                (self.config.max_element_rows,),
            )
            deleted = conn.total_changes - before
            conn.commit()
            if deleted > 100:
                conn.execute("VACUUM")
            self.prune_count += deleted
            self.last_prune_at = utc_now()

    def get_events(self, limit: int = 50, after: int = 0, event_type: str | None = None) -> list[dict]:
        with closing(self._connect()) as conn:
            query = "SELECT * FROM events WHERE id > ?"
            args: list[Any] = [after]
            if event_type:
                query += " AND event_type = ?"
                args.append(event_type)
            query += " ORDER BY id ASC LIMIT ?"
            args.append(limit)
            rows = conn.execute(query, args).fetchall()
        return [
            {
                "id": row["id"], "type": row["event_type"],
                "timestamp": row["created_at"], "data": json.loads(row["payload"]),
            }
            for row in rows
        ]

    def search_history(self, start: str | None, end: str | None, text: str | None, limit: int = 50) -> list[dict]:
        with closing(self._connect()) as conn:
            query = """SELECT o.*, e.name, e.element_key, e.source, e.observed_at
                       FROM observations o LEFT JOIN elements e ON e.observation_id = o.id
                       WHERE 1=1"""
            args: list[Any] = []
            if start:
                query += " AND o.captured_at >= ?"
                args.append(start)
            if end:
                query += " AND o.captured_at <= ?"
                args.append(end)
            if text:
                query += " AND (e.name LIKE ? OR o.active_application LIKE ?)"
                args.extend([f"%{text}%", f"%{text}%"])
            query += " ORDER BY o.id DESC LIMIT ?"
            args.append(limit)
            rows = conn.execute(query, args).fetchall()
        return [
            {
                "observation_id": row["id"],
                "captured_at": row["captured_at"],
                "active_application": row["active_application"],
                "element_key": row["element_key"],
                "name": row["name"],
                "source": row["source"],
                "observed_at": row["observed_at"],
            }
            for row in rows
        ]

    def stats(self) -> dict:
        with closing(self._connect()) as conn:
            counts = {
                table: conn.execute(f"SELECT COUNT(*) FROM {table}").fetchone()[0]
                for table in ("observations", "elements", "events", "snapshots")
            }
            oldest = conn.execute("SELECT MIN(captured_at) FROM observations").fetchone()[0]
            newest = conn.execute("SELECT MAX(captured_at) FROM observations").fetchone()[0]
            min_event = conn.execute("SELECT MIN(id) FROM events").fetchone()[0]
        size_mb = round(self.config.db_file.stat().st_size / 1048576, 2) if self.config.db_file.is_file() else 0
        return {
            "db_size_mb": size_mb,
            "rows": counts,
            "oldest_observation": oldest,
            "newest_observation": newest,
            "min_event_id": min_event or 0,
            "pruned_rows": self.prune_count,
            "last_prune_at": self.last_prune_at,
            "limits": {
                "max_observations": self.config.max_observations,
                "max_events": self.config.max_events,
                "max_element_rows": self.config.max_element_rows,
                "retain_observations_days": self.config.retain_observations_days,
                "retain_events_days": self.config.retain_events_days,
            },
        }

    def delete_visual_data(self, include_events: bool = False) -> dict:
        with closing(self._connect()) as conn:
            conn.execute("DELETE FROM elements")
            conn.execute("DELETE FROM observations")
            if include_events:
                conn.execute("DELETE FROM events")
            snapshots = conn.execute("SELECT file_path FROM snapshots").fetchall()
            for row in snapshots:
                try:
                    Path(row["file_path"]).unlink(missing_ok=True)
                except OSError:
                    pass
            conn.execute("DELETE FROM snapshots")
            conn.commit()
        return {"ok": True, "snapshots_deleted": len(snapshots)}
