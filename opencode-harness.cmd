@echo off
rem Start OpenCode with the Agent Browser config and your target project.
rem Usage: opencode-harness [C:\path\to\project]
rem
rem OpenCode is the agent harness. It is not bundled with Agent Browser:
rem install it once (https://opencode.ai/docs) and this wrapper finds it on PATH.
set AGENT_BROWSER_HARNESS=1
cd /d "%~dp0"
where opencode >nul 2>&1
if errorlevel 1 (
  echo.
  echo   OpenCode was not found on your PATH.
  echo.
  echo   OpenCode is the agent harness Agent Browser talks to. It is not bundled
  echo   with the app, so install it once and then run this command again:
  echo.
  echo     npm install -g opencode-ai
  echo.
  echo   See https://opencode.ai/docs for the other install methods.
  echo.
  exit /b 1
)
call opencode %*
