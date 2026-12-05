"""Screen capture with consent gating and no disk retention."""

from __future__ import annotations

import threading
import time
from dataclasses import dataclass
from datetime import datetime, timezone
from typing import Callable

from PIL import Image, ImageDraw

from .config import ObserverConfig
from .consent import ConsentStore
from .status import StatusMonitor


def utc_now() -> str:
    return datetime.now(timezone.utc).isoformat(timespec="milliseconds").replace("+00:00", "Z")


@dataclass
class Frame:
    image: Image.Image
    captured_at: str


class CaptureService:
    """Captures frames into memory only. Never writes screenshots to disk."""

    def __init__(self, config: ObserverConfig, consent: ConsentStore, status: StatusMonitor):
        self.config = config
        self.consent = consent
        self.status = status
        self._frame: Frame | None = None
        self._lock = threading.Lock()
        self._thread: threading.Thread | None = None
        self._paused = False
        self._stop = threading.Event()
        self._on_frame: Callable[[Frame], None] | None = None
        self._on_blocked: Callable[[str], None] | None = None
        self._fps_provider: Callable[[], float] | None = None

    @property
    def frame(self) -> Frame | None:
        with self._lock:
            return self._frame

    @property
    def paused(self) -> bool:
        return self._paused

    def region_delta(self, region: list[int] | None = None, threshold: int = 18) -> dict:
        """Compare the last captured frame with the previous one in a region.

        The last captured frame becomes the next baseline. Returns a numeric
        diff only; it never stores or writes images.
        """
        with self._lock:
            current = self._frame
            previous = getattr(self, "_previous_frame", None)
            if current is not None:
                self._previous_frame = current
        if current is None:
            return {"available": False, "reason": "no frame captured"}
        if previous is None:
            return {"available": False, "reason": "no previous frame"}
        import numpy as np

        a = np.asarray(previous.image.convert("L"), dtype=np.int16)
        b = np.asarray(current.image.convert("L"), dtype=np.int16)
        if region and len(region) == 4:
            x, y, w, h = region
            x0, y0 = max(0, x), max(0, y)
            x1, y1 = min(a.shape[1], x + w), min(a.shape[0], y + h)
            if x1 <= x0 or y1 <= y0:
                return {"available": False, "reason": "region outside screen"}
            a = a[y0:y1, x0:x1]
            b = b[y0:y1, x0:x1]
        if a.shape != b.shape:
            return {"available": False, "reason": "screen size changed"}
        delta = np.abs(a - b)
        changed = int(np.count_nonzero(delta > threshold))
        total = int(delta.size)
        return {
            "available": True,
            "changed_pixels": changed,
            "total_pixels": total,
            "changed_ratio": round(changed / max(total, 1), 6),
            "mean_delta": round(float(delta.mean()), 3),
            "region": region,
            "before": previous.captured_at,
            "after": current.captured_at,
        }

    def set_on_frame(self, callback: Callable[[Frame], None] | None) -> None:
        self._on_frame = callback

    def set_on_blocked(self, callback: Callable[[str], None] | None) -> None:
        """Register a callback invoked when a capture is dropped by policy."""
        self._on_blocked = callback

    def set_fps_provider(self, provider: Callable[[], float] | None) -> None:
        self._fps_provider = provider

    def pause(self) -> None:
        self._paused = True
        self.status.set_state("paused")

    def resume(self) -> None:
        self._paused = False
        self.status.set_state("monitoring" if self.consent.is_active() else "awaiting_consent")

    def stop(self) -> None:
        self._stop.set()
        self.status.set_state("stopped")
        if self._thread:
            self._thread.join(timeout=2)
            self._thread = None

    def foreground_app(self) -> str:
        try:
            import win32gui

            title = win32gui.GetWindowText(win32gui.GetForegroundWindow())
            return title or ""
        except Exception:
            return ""

    def _is_excluded_app(self, title: str) -> bool:
        lowered = title.lower()
        return any(name.lower() in lowered for name in self.config.excluded_apps if name)

    def observation_permitted(self) -> bool:
        """Return whether a new desktop or browser-page observation is allowed."""
        return self.observation_block_reason() is None

    def observation_block_reason(self) -> str | None:
        if not self.consent.is_active():
            return "awaiting_consent"
        if self._paused:
            return "paused"
        title = self.foreground_app()
        if title and self._is_excluded_app(title):
            return "excluded_app"
        return None

    def capture_once(self) -> Frame | None:
        reason = self.observation_block_reason()
        if reason:
            self.status.set_state(reason)
            self._notify_blocked(reason)
            return None
        try:
            kwargs = {}
            if self.config.region:
                x, y, w, h = self.config.region
                kwargs["bbox"] = (x, y, x + w, y + h)
            image = ImageGrab.grab(all_screens=False, **kwargs).convert("RGB")
            reason = self.observation_block_reason()
            if reason:
                self.status.set_state(reason)
                self._notify_blocked(reason)
                return None
            for region in self.config.excluded_regions:
                if len(region) != 4:
                    continue
                x, y, w, h = region
                ImageDraw.Draw(image).rectangle((x, y, x + w, y + h), fill=(0, 0, 0))
            reason = self.observation_block_reason()
            if reason:
                self.status.set_state(reason)
                self._notify_blocked(reason)
                return None
            frame = Frame(image=image, captured_at=utc_now())
            with self._lock:
                previous_frame = self._frame
                self._frame = frame
            reason = self.observation_block_reason()
            if reason:
                with self._lock:
                    if self._frame is frame:
                        self._frame = previous_frame
                self.status.set_state(reason)
                self._notify_blocked(reason)
                return None
            if self._on_frame:
                reason = self.observation_block_reason()
                if reason:
                    with self._lock:
                        if self._frame is frame:
                            self._frame = previous_frame
                    self.status.set_state(reason)
                    self._notify_blocked(reason)
                    return None
            self.status.note_capture()
            self.status.set_state("monitoring")
            if self._on_frame:
                self._on_frame(frame)
            return frame
        except Exception as exc:
            self.status.note_error(f"capture failed: {exc}")
            self.status.set_state("capture_error")
            return None

    def _notify_blocked(self, reason: str) -> None:
        """Notify policy listeners without holding the capture lock."""
        callback = self._on_blocked
        if callback:
            callback(reason)

    def start(self, fps: float | None = None) -> None:
        if self._thread:
            return
        base_rate = fps if fps is not None else self.config.sample_fps
        self._stop.clear()
        self.status.set_state("monitoring" if self.consent.is_active() else "awaiting_consent")

        def loop() -> None:
            while not self._stop.is_set():
                rate = base_rate
                if self._fps_provider:
                    try:
                        rate = float(self._fps_provider())
                    except Exception:
                        rate = base_rate
                rate = max(self.config.min_sample_fps, min(self.config.max_sample_fps, rate))
                interval = 1.0 / rate
                started = time.monotonic()
                self.capture_once()
                elapsed = time.monotonic() - started
                self._stop.wait(max(0.0, interval - elapsed))

        self._thread = threading.Thread(target=loop, daemon=True, name="observer-capture")
        self._thread.start()

    def self_test(self) -> dict:
        """Capture one frame into memory and return metadata only."""
        frame = self.capture_once()
        if not frame:
            return {"ok": False, "state": self.status.state}
        return {
            "ok": True,
            "captured_at": frame.captured_at,
            "width": frame.image.width,
            "height": frame.image.height,
            "disk_written": False,
        }


# Imported here to keep the module importable when Pillow is present but
# platform-specific capture is unavailable at import time.
from PIL import ImageGrab  # noqa: E402
