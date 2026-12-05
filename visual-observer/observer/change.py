"""Pixel-level change detection. No semantic interpretation happens here."""

from __future__ import annotations

from dataclasses import dataclass
from datetime import datetime, timezone

import numpy as np
from PIL import Image

from .config import ObserverConfig


def utc_now() -> str:
    return datetime.now(timezone.utc).isoformat(timespec="milliseconds").replace("+00:00", "Z")


@dataclass
class ChangeResult:
    changed: bool
    detected_at: str
    mean_delta: float
    changed_ratio: float
    region: list[int] | None
    signature: str | None = None


class ChangeDetector:
    """Downsampled NumPy difference gate for the perception pipeline."""

    def __init__(self, config: ObserverConfig):
        self.config = config
        self._previous: np.ndarray | None = None
        self._scale = 4

    def _prepare(self, image: Image.Image) -> np.ndarray:
        small = image.resize(
            (max(1, image.width // self._scale), max(1, image.height // self._scale))
        )
        return np.asarray(small.convert("L"), dtype=np.int16)

    def detect(self, image: Image.Image) -> ChangeResult:
        current = self._prepare(image)
        now = utc_now()
        if self._previous is None:
            self._previous = current
            return ChangeResult(True, now, 1.0, 1.0, [0, 0, image.width, image.height])
        if current.shape != self._previous.shape:
            self._previous = current
            return ChangeResult(True, now, 1.0, 1.0, [0, 0, image.width, image.height])
        delta = np.abs(current - self._previous)
        self._previous = current
        mean_delta = float(delta.mean()) / 255.0
        changed_pixels = int(np.count_nonzero(delta > 18))
        ratio = changed_pixels / float(delta.size)
        changed = (
            mean_delta >= self.config.change_threshold
            or ratio >= self.config.changed_pixel_ratio
        )
        region = None
        if changed:
            ys, xs = np.where(delta > 18)
            if len(xs):
                region = [
                    int(xs.min()) * self._scale,
                    int(ys.min()) * self._scale,
                    (int(xs.max()) - int(xs.min()) + 1) * self._scale,
                    (int(ys.max()) - int(ys.min()) + 1) * self._scale,
                ]
        signature = signature_of(image, region) if changed else None
        return ChangeResult(changed, now, round(mean_delta, 5), round(ratio, 5), region, signature)


def signature_of(image: Image.Image, region: list[int] | None = None) -> str:
    """Compact visual fingerprint of a region (16x16 luma hash)."""
    if region and len(region) == 4:
        x, y, w, h = region
        image = image.crop((x, y, x + w, y + h))
    small = image.convert("L").resize((16, 16))
    pixels = np.asarray(small, dtype=np.int16)
    mean = float(pixels.mean())
    bits = "".join("1" if v >= mean else "0" for v in pixels.flatten())
    return f"{int(round(mean)):03d}-{int(bits, 2):032x}"
