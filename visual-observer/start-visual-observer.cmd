@echo off
rem Start Visual Observer with its own data directory.
python "%~dp0run_observer.py" --data-dir "%~dp0data" %*
