"""Status reporting, resource monitoring, and visible monitoring indicator."""

from __future__ import annotations

import ctypes
import json
import threading
import time
from datetime import datetime, timezone
from typing import Any

from .consent import utc_now
from .config import ObserverConfig


class _ProcessMemoryCounters(ctypes.Structure):
    _fields_ = [
        ("cb", ctypes.c_ulong),
        ("PageFaultCount", ctypes.c_ulong),
        ("PeakWorkingSetSize", ctypes.c_size_t),
        ("WorkingSetSize", ctypes.c_size_t),
        ("QuotaPeakPagedPoolUsage", ctypes.c_size_t),
        ("QuotaPagedPoolUsage", ctypes.c_size_t),
        ("QuotaPeakNonPagedPoolUsage", ctypes.c_size_t),
        ("QuotaNonPagedPoolUsage", ctypes.c_size_t),
        ("PagefileUsage", ctypes.c_size_t),
        ("PeakPagefileUsage", ctypes.c_size_t),
    ]


def resource_usage() -> dict[str, Any]:
    usage: dict[str, Any] = {"cpu_percent": None, "rss_mb": None}
    try:
        import psutil  # optional; not required by the MVP

        process = psutil.Process()
        usage["cpu_percent"] = round(process.cpu_percent(interval=None), 1)
        usage["rss_mb"] = round(process.memory_info().rss / 1048576, 1)
        return usage
    except Exception:
        pass
    try:
        from ctypes import wintypes

        psapi = ctypes.windll.psapi
        fn = psapi.GetProcessMemoryInfo
        fn.argtypes = [wintypes.HANDLE, ctypes.POINTER(_ProcessMemoryCounters), wintypes.DWORD]
        fn.restype = wintypes.BOOL
        counters = _ProcessMemoryCounters()
        counters.cb = ctypes.sizeof(counters)
        handle = ctypes.windll.kernel32.GetCurrentProcess()
        if fn(handle, ctypes.byref(counters), counters.cb):
            usage["rss_mb"] = round(counters.WorkingSetSize / 1048576, 1)
    except Exception:
        pass
    return usage


class StatusMonitor:
    """Tracks observer health without touching visual data."""

    def __init__(self, config: ObserverConfig):
        self.config = config
        self.started_at = utc_now()
        self.state = "stopped"
        self.last_capture_at: str | None = None
        self.last_observation_at: str | None = None
        self.frames_captured = 0
        self.errors: list[str] = []
        self.queue_depth = 0
        self._lock = threading.Lock()
        self._last_cpu_sample = (time.process_time(), time.monotonic())

    def set_state(self, state: str) -> None:
        with self._lock:
            self.state = state

    def note_capture(self) -> None:
        with self._lock:
            self.frames_captured += 1
            self.last_capture_at = utc_now()

    def note_observation(self) -> None:
        with self._lock:
            self.last_observation_at = utc_now()

    def note_error(self, message: str) -> None:
        with self._lock:
            self.errors.append(f"{utc_now()} {message[:200]}")
            self.errors = self.errors[-20:]

    def snapshot(self, consent: dict | None = None) -> dict[str, Any]:
        now_cpu = time.process_time()
        now_wall = time.monotonic()
        cpu_percent = None
        with self._lock:
            last_cpu, last_wall = self._last_cpu_sample
            if now_wall > last_wall:
                cpu_percent = round((now_cpu - last_cpu) / (now_wall - last_wall) * 100, 1)
            self._last_cpu_sample = (now_cpu, now_wall)
            snap = {
                "observer_status": self.state,
                "started_at": self.started_at,
                "timestamp": utc_now(),
                "last_capture_at": self.last_capture_at,
                "last_observation_at": self.last_observation_at,
                "frames_captured": self.frames_captured,
                "queue_depth": self.queue_depth,
                "recent_errors": list(self.errors),
                "consent": consent,
            }
        usage = resource_usage()
        snap.update(usage)
        if cpu_percent is not None:
            snap["cpu_percent"] = cpu_percent
        return snap

    def write_snapshot(self, consent: dict | None = None) -> None:
        """Write a small status file; never contains visual data."""
        path = self.config.status_file
        tmp = path.with_suffix(".json.tmp")
        tmp.write_text(
            json.dumps(self.snapshot(consent), indent=2), encoding="utf-8"
        )
        tmp.replace(path)


class VisibleIndicator:
    """Small always-on-top text window showing monitoring state.

    Uses win32gui directly; no tray dependency. It never captures input.
    """

    def __init__(self, text: str = "VISUAL OBSERVER: STOPPED"):
        self.text = text
        self._thread: threading.Thread | None = None
        self._hwnd: int | None = None
        self._ready = threading.Event()
        self._stop = threading.Event()

    def start(self) -> None:
        if self._thread:
            return
        self._thread = threading.Thread(target=self._run, daemon=True)
        self._thread.start()
        self._ready.wait(timeout=3)

    def set_text(self, text: str) -> None:
        self.text = text
        if self._hwnd:
            try:
                import win32gui

                win32gui.SetWindowText(self._hwnd, text)
            except Exception:
                pass

    def stop(self) -> None:
        self._stop.set()
        if self._hwnd:
            try:
                import win32gui

                win32gui.PostMessage(self._hwnd, 0x0010, 0, 0)  # WM_CLOSE
            except Exception:
                pass

    def _run(self) -> None:
        try:
            import win32gui

            user32 = ctypes.windll.user32
            screen_w = user32.GetSystemMetrics(0)
            screen_h = user32.GetSystemMetrics(1)
            wc = win32gui.WNDCLASS()
            wc.lpfnWndProc = {0x0002: self._on_destroy}  # WM_DESTROY
            wc.hInstance = win32gui.GetModuleHandle(None)
            wc.lpszClassName = "VisualObserverStatus"
            try:
                win32gui.RegisterClass(wc)
            except Exception:
                pass
            hwnd = win32gui.CreateWindow(
                wc.lpszClassName,
                self.text,
                0x80000000,  # WS_POPUP (standalone window)
                screen_w - 280,
                screen_h - 60,
                270,
                30,
                0,
                0,
                wc.hInstance,
                None,
            )
            self._hwnd = hwnd
            win32gui.ShowWindow(hwnd, 4)  # SW_SHOWNOACTIVATE
            win32gui.SetWindowPos(hwnd, -1, 0, 0, 0, 0, 1 | 2 | 16)  # TOPMOST, no move/size/activate
            self._ready.set()
            while not self._stop.is_set():
                win32gui.PumpWaitingMessages()
                time.sleep(0.1)
            win32gui.DestroyWindow(hwnd)
        except Exception:
            self._ready.set()
        finally:
            self._hwnd = None

    def _on_destroy(self, hwnd: int, msg: int, wparam: int, lparam: int) -> int:
        import win32gui

        win32gui.PostQuitMessage(0)
        return 0
