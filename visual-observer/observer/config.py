"""Configuration for Visual Observer.

All settings are local. Defaults are privacy-preserving and low-resource.
"""

from __future__ import annotations

import json
import os
from dataclasses import asdict, dataclass, field
from pathlib import Path
from typing import Any


@dataclass
class ObserverConfig:
    data_dir: Path = Path("data")
    sample_fps: float = 1.0
    min_sample_fps: float = 0.3
    max_sample_fps: float = 2.0
    change_threshold: float = 0.02
    changed_pixel_ratio: float = 0.002
    region: list[int] | None = None
    excluded_apps: list[str] = field(
        default_factory=lambda: ["cmd.exe - opencode", "password manager", "keepass", "1password"]
    )
    excluded_regions: list[list[int]] = field(
        default_factory=lambda: [[0, 0, 520, 1100]]
    )
    element_ttl_ms: int = 1500
    fresh_window_ms: int = 1500
    perception_cache_ttl_s: float = 12.0
    retain_observations_days: int = 1
    retain_events_days: int = 2
    max_observations: int = 500
    max_events: int = 1000
    max_element_rows: int = 10000
    retain_snapshots: bool = False
    max_snapshots: int = 50
    api_port: int = 18765
    sse_queue_size: int = 256
    heartbeat_seconds: int = 15
    visible_indicator: bool = True
    api_enabled: bool = True
    capture_page_text_on_change: bool = True
    browser_snapshot_interval_s: float = 2.0
    desktop_perception_interval_s: float = 5.0
    browser_snapshot_timeout_s: float = 8.0
    max_page_text_chars: int = 200_000

    def __post_init__(self) -> None:
        self.data_dir = Path(self.data_dir)
        self.normalize()

    def normalize(self) -> None:
        self.sample_fps = max(
            float(self.min_sample_fps),
            min(float(self.max_sample_fps), float(self.sample_fps)),
        )
        self.browser_snapshot_interval_s = max(
            0.5, min(60.0, float(self.browser_snapshot_interval_s))
        )
        self.desktop_perception_interval_s = max(
            1.0, min(120.0, float(self.desktop_perception_interval_s))
        )
        self.browser_snapshot_timeout_s = max(
            1.0, min(30.0, float(self.browser_snapshot_timeout_s))
        )
        self.max_page_text_chars = max(
            1_000, min(2_000_000, int(self.max_page_text_chars))
        )

    @property
    def consent_file(self) -> Path:
        return self.data_dir / "consent.json"

    @property
    def token_file(self) -> Path:
        return self.data_dir / "api-token.txt"

    @property
    def status_file(self) -> Path:
        return self.data_dir / "status.json"

    @property
    def db_file(self) -> Path:
        return self.data_dir / "observer.db"

    @classmethod
    def load(cls, data_dir: str | os.PathLike[str] | None = None) -> "ObserverConfig":
        cfg = cls()
        if data_dir:
            cfg.data_dir = Path(data_dir)
        path = cfg.data_dir / "config.json"
        if path.is_file():
            try:
                raw = json.loads(path.read_text(encoding="utf-8"))
                for key, value in raw.items():
                    if hasattr(cfg, key):
                        setattr(cfg, key, value)
            except (OSError, ValueError):
                pass  # keep defaults on malformed config
        cfg.normalize()
        return cfg

    def to_dict(self) -> dict[str, Any]:
        out = asdict(self)
        out["data_dir"] = str(self.data_dir)
        return out

    def ensure_dirs(self) -> None:
        self.data_dir.mkdir(parents=True, exist_ok=True)
