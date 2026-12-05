"""Explicit monitoring consent.

Capture is impossible until a user explicitly grants consent. Revocation
takes effect on the next capture attempt.
"""

from __future__ import annotations

import json
import secrets
from datetime import datetime, timezone
from pathlib import Path

from .config import ObserverConfig


def utc_now() -> str:
    return datetime.now(timezone.utc).isoformat(timespec="milliseconds").replace("+00:00", "Z")


class ConsentStore:
    def __init__(self, config: ObserverConfig):
        self.config = config
        self.config.ensure_dirs()

    def status(self) -> dict:
        path = self.config.consent_file
        if not path.is_file():
            return {"granted": False, "granted_at": None, "revoked_at": None}
        try:
            data = json.loads(path.read_text(encoding="utf-8"))
        except (OSError, ValueError):
            return {"granted": False, "granted_at": None, "revoked_at": None}
        return {
            "granted": bool(data.get("granted", False)),
            "granted_at": data.get("granted_at"),
            "revoked_at": data.get("revoked_at"),
        }

    def is_active(self) -> bool:
        return self.status()["granted"]

    def grant(self) -> dict:
        data = self.status()
        record = {
            "granted": True,
            "granted_at": data.get("granted_at") or utc_now(),
            "revoked_at": None,
        }
        self._write(record)
        return record

    def revoke(self) -> dict:
        record = {
            "granted": False,
            "granted_at": self.status().get("granted_at"),
            "revoked_at": utc_now(),
        }
        self._write(record)
        return record

    def _write(self, record: dict) -> None:
        tmp = self.config.consent_file.with_suffix(".json.tmp")
        tmp.write_text(json.dumps(record, indent=2), encoding="utf-8")
        tmp.replace(self.config.consent_file)

    def api_token(self) -> str:
        """Return the local API token, creating it on first use."""
        path = self.config.token_file
        if path.is_file():
            token = path.read_text(encoding="ascii").strip()
            if token:
                return token
        token = secrets.token_urlsafe(32)
        path.write_text(token, encoding="ascii")
        try:
            path.chmod(0o600)
        except OSError:
            pass
        return token
