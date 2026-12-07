param(
  [string]$Version = "0.1.2",
  [string]$ObserverSource = ""
)

$root = Split-Path -Parent $PSScriptRoot
$stage = Join-Path $PSScriptRoot "staging"
if (Test-Path $stage) { Remove-Item $stage -Recurse -Force }
New-Item -ItemType Directory -Force -Path $stage | Out-Null

$files = @(
  "target/release/agent-browser.exe",
  "opencode.jsonc",
  ".opencode/opencode.jsonc",
  "opencode.cloud.jsonc",
  "opencode.local.jsonc",
  "runtime/llama-cpu.zip",
  "runtime/llama-cpu.sha256",
  "AGENTS.md",
  "HARNESS.md",
  "README.md",
  "DESIGN.md",
  "LICENSE",
  "start-agent-browser.ps1",
  "opencode-harness.cmd",
  "apply-update.ps1",
  "tests/fixture.html",
  "assets/terminal/index.html",
  "assets/terminal/toolbar.html",
  "assets/terminal/divider.html",
  "assets/terminal/rail.html",
  "assets/terminal/newtab.html",
  "assets/terminal/settings.html",
  "assets/terminal/tabs.html",
  "assets/terminal/model.html",
  "assets/terminal/theme.css",
  "assets/terminal/xterm.min.js",
  "assets/terminal/xterm.min.css",
  "assets/terminal/addon-fit.min.js",
  "assets/terminal/LICENSE",
  "assets/terminal/LICENSE-xterm",
  "assets/terminal/icons.css",
  "assets/icons/LICENSE",
  "assets/icons/arrow-left.svg",
  "assets/icons/arrow-right.svg",
  "assets/icons/rotate-cw.svg",
  "assets/icons/house.svg",
  "assets/icons/x.svg",
  "assets/icons/plus.svg",
  "assets/icons/globe.svg",
  "assets/icons/circle-play.svg",
  "assets/icons/app-window.svg",
  "assets/icons/monitor.svg",
  "assets/icons/download.svg",
  "assets/icons/external-link.svg",
  "assets/icons/panel-bottom.svg",
  "assets/icons/panel-left.svg",
  "assets/icons/search.svg",
  "assets/app.ico"
)
foreach ($f in $files) {
  $src = Join-Path $root $f
  if (-not (Test-Path $src)) { throw "staging file missing: $f" }
  $dest = Join-Path $stage $f
  $dir = Split-Path -Parent $dest
  if (-not (Test-Path $dir)) { New-Item -ItemType Directory -Force -Path $dir | Out-Null }
  Copy-Item $src $dest -Force
}

# policy() reads agent-policy.json beside the executable, which is installed
# at target\release\agent-browser.exe — not at the installation root.
$policySrc = Join-Path $root "agent-policy.json"
if (-not (Test-Path $policySrc)) { throw "staging file missing: agent-policy.json" }
$policyDest = Join-Path $stage "target\release\agent-policy.json"
New-Item -ItemType Directory -Force -Path (Split-Path -Parent $policyDest) | Out-Null
Copy-Item $policySrc $policyDest -Force

# Bundle the independent Visual Observer tool (Python, no LLM). The release
# workflow checks out its source explicitly; local staging uses the sibling
# checkout used by the development workspace.
if ([string]::IsNullOrWhiteSpace($ObserverSource)) {
  $developmentSource = Join-Path (Split-Path -Parent $root) "visual-observer"
  $bundledSource = Join-Path $root "visual-observer"
  if (Test-Path (Join-Path $developmentSource "mcp_server.py")) {
    $ObserverSource = $developmentSource
  } else {
    $ObserverSource = $bundledSource
  }
}
if (-not (Test-Path (Join-Path $ObserverSource "mcp_server.py"))) {
  throw "Visual Observer source missing or incomplete: $ObserverSource"
}
$observerSrc = (Resolve-Path $ObserverSource).Path
$observerDest = Join-Path $stage "visual-observer"
New-Item -ItemType Directory -Force -Path $observerDest | Out-Null
Get-ChildItem -Path $observerSrc -File | ForEach-Object {
  Copy-Item $_.FullName (Join-Path $observerDest $_.Name) -Force
}
foreach ($dir in @("observer", "tests")) {
  $srcDir = Join-Path $observerSrc $dir
  if (Test-Path $srcDir) {
    Copy-Item $srcDir (Join-Path $observerDest $dir) -Recurse -Force
  }
}
# Never ship local consent/token/database files.
Get-ChildItem -Path $observerDest -Recurse -Directory -Filter "__pycache__" |
  ForEach-Object { Remove-Item $_.FullName -Recurse -Force }

"staged $($files.Count + 1) files into $stage"
