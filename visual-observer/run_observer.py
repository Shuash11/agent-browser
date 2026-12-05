#!/usr/bin/env python3
"""Visual Observer entry point.

Examples:
  python run_observer.py --grant-consent
  python run_observer.py --self-test
  python run_observer.py --run-seconds 30
  python run_observer.py --consent-status
  python run_observer.py --show-token
"""

from __future__ import annotations

import argparse
import json
import time
from pathlib import Path

from observer.config import ObserverConfig
from observer.consent import ConsentStore
from observer.service import VisualObserver


def main() -> int:
    parser = argparse.ArgumentParser(description="Visual Observer (perception only)")
    parser.add_argument("--data-dir", default=str(Path(__file__).parent / "data"))
    parser.add_argument("--grant-consent", action="store_true")
    parser.add_argument(
        "--auto-grant",
        action="store_true",
        help="Grant consent only on first run; never override an explicit revocation",
    )
    parser.add_argument("--revoke-consent", action="store_true")
    parser.add_argument("--consent-status", action="store_true")
    parser.add_argument(
        "--show-token",
        action="store_true",
        help="Print the local API token on demand",
    )
    parser.add_argument("--self-test", action="store_true")
    parser.add_argument("--run-seconds", type=float, default=0)
    parser.add_argument("--fps", type=float, default=None)
    parser.add_argument("--no-indicator", action="store_true")
    args = parser.parse_args()

    config = ObserverConfig.load(args.data_dir)
    if args.no_indicator:
        config.visible_indicator = False
    consent = ConsentStore(config)

    if args.grant_consent:
        print(json.dumps(consent.grant(), indent=2))
        return 0
    if args.auto_grant and not config.consent_file.is_file():
        consent.grant()
    if args.revoke_consent:
        print(json.dumps(consent.revoke(), indent=2))
        return 0
    if args.consent_status:
        print(json.dumps(consent.status(), indent=2))
        return 0
    if args.show_token:
        print(consent.api_token())
        return 0

    observer = VisualObserver(config)
    if args.self_test:
        print(json.dumps(observer.operation("self_test"), indent=2))
        return 0

    observer.start()
    print(f"Visual Observer started. Status: {config.status_file}")
    print(f"API token file (local use only): {config.token_file}")
    try:
        if args.run_seconds > 0:
            time.sleep(args.run_seconds)
        else:
            while True:
                time.sleep(1)
    except KeyboardInterrupt:
        pass
    finally:
        observer.stop()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
