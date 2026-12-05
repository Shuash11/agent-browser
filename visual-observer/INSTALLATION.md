# Installation

## Requirements

- Windows 11
- Python 3.12 (the project venv at `../../.venv` is used in development)
- Dependencies: Pillow, NumPy, pywin32 (`win32gui`), `uiautomation`

The project venv already contains Pillow, NumPy, and pywin32. Install the one missing small package:

```bash
../../.venv/Scripts/python.exe -m pip install uiautomation
```

No OCR engine, OpenCV, FastAPI, or vision model is required.

## Automatic start

Agent Browser starts the observer automatically. It uses `python` from PATH, so Python must have Pillow, NumPy, pywin32, and `uiautomation` installed in the global environment as well:

```bash
python -m pip install pillow numpy pywin32 uiautomation
```

## Run manually

```bash
../../.venv/Scripts/python.exe run_observer.py --grant-consent
../../.venv/Scripts/python.exe run_observer.py
```

Stop with Ctrl+C, or revoke monitoring consent:

```bash
../../.venv/Scripts/python.exe run_observer.py --revoke-consent
```

## Data location

All local state is under `tools/visual-observer/data/`:

- `consent.json` — explicit monitoring consent record
- `api-token.txt` — localhost API token (secret; do not share)
- `status.json` — non-visual health/status snapshot
- `observer.db` — SQLite observations, elements, events

No screenshots are written by default.

## Verification

```bash
../../.venv/Scripts/python.exe run_observer.py --self-test
../../.venv/Scripts/python.exe -m unittest discover -s tests -p "test_*.py"
```

## Privacy controls

- Exclude apps/regions in `data/config.json` before starting.
- The harness terminal panel is excluded by default via `excluded_apps` / `excluded_regions`.
- Password-field values are never read or stored.
- `delete_visual_data` API operation removes stored observations/snapshots.
