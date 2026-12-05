"""Interchangeable perception sources.

The observer combines deterministic Windows UI Automation for desktop controls
with the Agent Browser active-tab DOM source for visible page text and safe
control metadata. OCR/object detection/VLM sources can be added later by
implementing `PerceptionSource` without changing the pipeline.
"""

from __future__ import annotations

import time
from dataclasses import dataclass, field
from datetime import datetime, timezone
from typing import Protocol


def utc_now() -> str:
    return datetime.now(timezone.utc).isoformat(timespec="milliseconds").replace("+00:00", "Z")


@dataclass
class ElementObservation:
    element_key: str
    element_type: str
    name: str
    bounds: list[int]
    source: str
    observed_at: str
    confidence: float | None = None
    redacted: bool = False
    window_id: str | None = None
    window_title: str | None = None


class PerceptionSource(Protocol):
    name: str

    def perceive(self, changed_region: list[int] | None = None) -> list[ElementObservation]:
        ...


class UIAPerception:
    """Deterministic accessible-element source; never reads control values."""

    name = "uia"

    def __init__(
        self,
        max_nodes: int = 3000,
        time_budget_ms: int = 3000,
        cache_ttl_s: float = 12.0,
        excluded_apps: list[str] | None = None,
    ):
        self.max_nodes = max_nodes
        self.time_budget_ms = time_budget_ms
        self.cache_ttl_s = cache_ttl_s
        self.excluded_apps = [item.lower() for item in (excluded_apps or []) if item]
        self._cache: dict[str, tuple[float, list[ElementObservation]]] = {}
        self._root_cache: tuple[float, object] | None = None
        self._cache_lock = __import__("threading").Lock()
        self.last_scan_complete = True
        self.last_scan_error: str | None = None
        self.last_scan_windows = 0
        self.last_scan_window_count = 0
        self.last_scan_nodes = 0
        self.last_perceive_nodes = 0

    def invalidate(self) -> None:
        """Drop cached UIA state; the next perceive() performs a fresh scan."""
        with self._cache_lock:
            self._cache.clear()
            self._root_cache = None

    @staticmethod
    def _window_id(control, fallback_index: int) -> str:
        try:
            handle = int(control.NativeWindowHandle or 0)
        except Exception:
            handle = 0
        try:
            process_id = int(control.ProcessId or 0)
        except Exception:
            process_id = 0
        if handle:
            return f"{process_id}:{handle:x}"
        try:
            raw_runtime_id = control.GetRuntimeId()
        except Exception:
            raw_runtime_id = None
        if raw_runtime_id:
            runtime_id = ".".join(str(part) for part in raw_runtime_id)
            if runtime_id:
                return f"{process_id}:runtime:{runtime_id}"
        try:
            title = str(control.Name or "")
        except Exception:
            title = ""
        return f"{title}:{fallback_index}"

    def visible_windows(self) -> list[tuple[str, str, object]]:
        """Enumerate visible top-level windows worth observing."""
        try:
            import uiautomation as auto
        except Exception as exc:
            self.last_scan_complete = False
            self.last_scan_error = f"UI Automation import failed: {type(exc).__name__}"
            return []
        windows: list[tuple[str, str, object]] = []
        built_in_exclusions = (
            "opencode", "cmd.exe", "agent browser", "visual observer", "program manager",
        )
        excluded = tuple(self.excluded_apps) + built_in_exclusions
        try:
            for index, candidate in enumerate(auto.GetRootControl().GetChildren()):
                if candidate.ControlTypeName != "WindowControl" or not candidate.Name:
                    continue
                lowered = candidate.Name.lower()
                if any(name in lowered for name in excluded):
                    continue
                try:
                    if candidate.IsOffscreen:
                        continue
                except Exception:
                    pass
                rect = candidate.BoundingRectangle
                if rect.right <= rect.left or rect.bottom <= rect.top:
                    continue
                title = str(candidate.Name)
                windows.append((self._window_id(candidate, index), title, candidate))
        except Exception as exc:
            self.last_scan_complete = False
            self.last_scan_error = f"UI Automation window enumeration failed: {type(exc).__name__}"
        return windows

    def perceive_all(self, changed_region: list[int] | None = None) -> list[ElementObservation]:
        """Observe every visible application window, not a single browser."""
        self.last_scan_error = None
        self.last_scan_complete = True
        windows = self.visible_windows()
        result: list[ElementObservation] = []
        deadline = time.monotonic() + self.time_budget_ms / 1000.0
        remaining_nodes = self.max_nodes
        self.last_scan_windows = 0
        self.last_scan_window_count = len(windows)
        self.last_scan_nodes = 0
        for window_id, title, window in windows:
            if remaining_nodes <= 0 or time.monotonic() >= deadline:
                self.last_scan_complete = False
                break
            observed = self.perceive(
                changed_region,
                root=window,
                window_id=window_id,
                window_title=title,
                deadline=deadline,
                node_limit=remaining_nodes,
            )
            result.extend(observed)
            consumed_nodes = self.last_perceive_nodes
            self.last_scan_nodes += consumed_nodes
            remaining_nodes -= consumed_nodes
            self.last_scan_windows += 1
            if remaining_nodes <= 0 or time.monotonic() >= deadline:
                self.last_scan_complete = False
                break
        if self.last_scan_windows < self.last_scan_window_count:
            self.last_scan_complete = False
        return result

    def perceive(
        self,
        changed_region: list[int] | None = None,
        root=None,
        window_id: str | None = None,
        window_title: str | None = None,
        deadline: float | None = None,
        node_limit: int | None = None,
    ) -> list[ElementObservation]:
        try:
            import uiautomation as auto
        except Exception as exc:
            self.last_scan_complete = False
            self.last_scan_error = f"UI Automation import failed: {type(exc).__name__}"
            self.last_perceive_nodes = 0
            return []
        # Prefer a real browser window. Agent Browser's own terminal tab has
        # no useful accessible controls, and walking the whole desktop is too
        # slow at the capture rate.
        if root is None and self._root_cache and time.monotonic() - self._root_cache[0] <= self.cache_ttl_s:
            root = self._root_cache[1]
        try:
            if root is None:
                for candidate in auto.GetRootControl().GetChildren():
                    if candidate.ControlTypeName != "WindowControl" or not candidate.Name:
                        continue
                    lowered = candidate.Name.lower()
                    if any(k in lowered for k in ("chrome", "edge", "firefox", "brave", "agent browser")):
                        r = candidate.BoundingRectangle
                        if r.right > r.left and r.bottom > r.top:
                            root = candidate
                            break
                self._root_cache = (time.monotonic(), root)
        except Exception:
            root = None
        if root is None:
            try:
                root = auto.GetForegroundControl()
            except Exception:
                root = auto.GetRootControl()
        if window_title is None and root is not None:
            try:
                window_title = str(root.Name or "")
            except Exception:
                window_title = ""
        if window_id is None:
            window_id = self._window_id(root, 0) if root is not None else "desktop"
        cache_key = window_id or "desktop"
        now = time.monotonic()
        with self._cache_lock:
            cached = self._cache.get(cache_key)
            if cached and now - cached[0] <= self.cache_ttl_s:
                self.last_perceive_nodes = 0
                if changed_region:
                    return [e for e in cached[1] if intersects(e.bounds, changed_region)]
                return list(cached[1][:node_limit] if node_limit is not None else cached[1])
        out: list[ElementObservation] = []
        scan_deadline = min(now + self.time_budget_ms / 1000.0, deadline) if deadline else (
            now + self.time_budget_ms / 1000.0
        )
        scan_limit = min(self.max_nodes, node_limit) if node_limit is not None else self.max_nodes
        visited = 0
        self.last_perceive_nodes = 0
        scan_failed = False
        # Chrome's top-level window is often a 0x0 shell; descend into its
        # first child that has real bounds.
        if root is not None:
            try:
                r = root.BoundingRectangle
                if r.right <= r.left or r.bottom <= r.top:
                    for child in root.GetChildren():
                        cr = child.BoundingRectangle
                        if cr.right > cr.left and cr.bottom > cr.top:
                            root = child
                            break
            except Exception:
                pass

        def walk(control, depth: int, path: str) -> None:
            nonlocal visited, scan_failed
            if visited >= scan_limit or time.monotonic() > scan_deadline:
                return
            visited += 1
            try:
                ctype = getattr(control, "ControlTypeName", "Unknown")
                name = control.Name or ""
                is_password = bool(getattr(control, "IsPassword", False))
                rect = control.BoundingRectangle
                bounds = [
                    int(rect.left), int(rect.top),
                    int(rect.right - rect.left), int(rect.bottom - rect.top),
                ]
                if bounds[2] < 2 or bounds[3] < 2:
                    return
                if changed_region and not intersects(bounds, changed_region):
                    return
                if is_password:
                    name = "[password field]"
                ident = ""
                try:
                    ident = control.AutomationId or ""
                except Exception:
                    pass
                runtime_id = ""
                try:
                    raw_runtime_id = control.GetRuntimeId()
                    if raw_runtime_id:
                        runtime_id = ".".join(str(part) for part in raw_runtime_id)
                except Exception:
                    pass
                identity = runtime_id or f"{ident or name}@{path}"
                key = f"uia:{window_id}:{ctype}:{identity}"
                out.append(ElementObservation(
                    element_key=key,
                    element_type=str(ctype),
                    name=name,
                    bounds=bounds,
                    source=self.name,
                    observed_at=utc_now(),
                    confidence=None,
                    redacted=is_password,
                    window_id=window_id,
                    window_title=window_title,
                ))
                if depth < 16:
                    for child_index, child in enumerate(control.GetChildren()):
                        walk(child, depth + 1, f"{path}.{child_index}")
            except Exception as exc:
                scan_failed = True
                self.last_scan_complete = False
                self.last_scan_error = f"UI Automation child traversal failed: {type(exc).__name__}"
                return

        try:
            for child_index, child in enumerate(root.GetChildren()):
                walk(child, 0, str(child_index))
                if time.monotonic() > scan_deadline:
                    break
        except Exception as exc:
            scan_failed = True
            self.last_scan_complete = False
            self.last_scan_error = f"UI Automation child traversal failed: {type(exc).__name__}"
        within_budget = visited < scan_limit and time.monotonic() <= scan_deadline
        if not scan_failed and within_budget:
            with self._cache_lock:
                self._cache[cache_key] = (time.monotonic(), list(out))
        self.last_perceive_nodes = visited
        return out


def intersects(a: list[int], b: list[int]) -> bool:
    ax, ay, aw, ah = a
    bx, by, bw, bh = b
    return not (ax + aw < bx or bx + bw < ax or ay + ah < by or by + bh < ay)
