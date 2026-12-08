param(
  [string]$Version = "0.1.2",
  [string]$ObserverSource = "",
  [string]$BundleCache = "",
  [switch]$SkipBundle
)

$ErrorActionPreference = "Stop"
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
# at target\release\agent-browser.exe - not at the installation root.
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

# ---------------------------------------------------------------------------
# Bundled runtime
#
# The installer ships a private Python runtime so the Visual Observer MCP
# server works on a machine that has never had Python installed. The agent
# harness (OpenCode) and LLM weights are deliberately not bundled: the user
# chooses and installs the harness, and no model weights ship with the app.
# ---------------------------------------------------------------------------
function Expand-ArchiveFile([string]$Source, [string]$Destination) {
  Add-Type -AssemblyName System.IO.Compression.FileSystem
  $destFull = [System.IO.Path]::GetFullPath($Destination)
  if (-not (Test-Path $destFull)) {
    New-Item -ItemType Directory -Force -Path $destFull | Out-Null
  }
  $zip = [System.IO.Compression.ZipFile]::OpenRead($Source)
  try {
    foreach ($entry in $zip.Entries) {
      $target = [System.IO.Path]::GetFullPath((Join-Path $destFull $entry.FullName))
      # Refuse entries that would write outside the destination.
      if (-not $target.StartsWith($destFull, [System.StringComparison]::OrdinalIgnoreCase)) {
        throw "archive entry escapes the destination: $($entry.FullName)"
      }
      if ([string]::IsNullOrEmpty($entry.Name)) {
        New-Item -ItemType Directory -Force -Path $target | Out-Null
        continue
      }
      $parent = Split-Path -Parent $target
      if (-not (Test-Path $parent)) { New-Item -ItemType Directory -Force -Path $parent | Out-Null }
      [System.IO.Compression.ZipFileExtensions]::ExtractToFile($entry, $target, $true)
    }
  } finally {
    $zip.Dispose()
  }
}

function Get-FileSha256([string]$Path) {
  (Get-FileHash -Path $Path -Algorithm SHA256).Hash.ToLowerInvariant()
}

$bundleComponents = @()
if (-not $SkipBundle) {
  $manifestPath = Join-Path $PSScriptRoot "bundle-manifest.json"
  if (-not (Test-Path $manifestPath)) { throw "bundle manifest missing: $manifestPath" }
  if ([string]::IsNullOrWhiteSpace($BundleCache)) { $BundleCache = Join-Path $PSScriptRoot "cache" }
  $manifest = Get-Content $manifestPath -Raw | ConvertFrom-Json

  foreach ($component in @($manifest.components)) {
    $fileName = [System.IO.Path]::GetFileName(([Uri]$component.url).AbsolutePath)
    $cached = Join-Path $BundleCache $fileName
    if (-not (Test-Path $cached)) {
      throw "bundled artifact missing from the cache: $fileName`nRun installer/fetch-bundle.ps1 first."
    }
    $hash = Get-FileSha256 $cached
    if ($hash -ne $component.sha256) {
      throw "$($component.id): cached artifact has the wrong hash`n  expected $($component.sha256)`n  actual   $hash"
    }
    $destination = Join-Path $stage $component.destination
    Expand-ArchiveFile $cached $destination
    $bundleComponents += $component
  }

  # The embeddable Python ignores PYTHONPATH and the normal site-packages
  # layout until site.main() runs, so the path file has to be rewritten to
  # include the bundled packages directory.
  $pythonDir = Join-Path $stage "runtime\python"
  $pth = Get-ChildItem -Path $pythonDir -Filter "python*._pth" -File | Select-Object -First 1
  if (-not $pth) { throw "bundled Python is missing its path file" }
  $stdlib = (Get-Content $pth.FullName | Where-Object { $_.Trim() -and -not $_.Trim().StartsWith("#") } | Select-Object -First 1)
  if (-not $stdlib) { throw "bundled Python path file has no standard library entry" }
  @(
    $stdlib.Trim(),
    ".",
    "Lib\site-packages",
    "import site"
  ) | Set-Content -Path $pth.FullName -Encoding ASCII

  # A path file also stops Python from adding the script's own directory to
  # sys.path, which would leave the observer's "observer" package unimportable.
  # A .pth file in site-packages puts it back, relative to the interpreter, so
  # the install folder can be moved anywhere.
  $observerPth = Join-Path $pythonDir "Lib\site-packages\agent-browser-observer.pth"
  @(
    "# Makes the bundled Visual Observer package importable.",
    "# The embeddable Python ignores the script directory, so the package's",
    "# parent folder is added relative to the interpreter instead.",
    "import os, sys; p = os.path.normpath(os.path.join(os.path.dirname(sys.executable), '..', '..', 'visual-observer')); p in sys.path or sys.path.append(p)"
  ) | Set-Content -Path $observerPth -Encoding ASCII

  # A short notice so the bundled third-party code is accounted for.
  $notices = @(
    "# Third-party notices",
    "",
    "Agent Browser bundles the artifacts below so that its MCP servers run on a",
    "machine with no other software installed. The agent harness (OpenCode) and",
    "LLM model weights are not bundled.",
    ""
  )
  foreach ($component in $bundleComponents) {
    $notices += "- **$($component.name)** - $($component.license). $($component.url)"
  }
  $notices | Set-Content -Path (Join-Path $stage "THIRD-PARTY-NOTICES.md") -Encoding UTF8

  # Prove the bundle is complete before it ships: the private interpreter must
  # be able to import everything the observer needs and find the observer
  # package itself. A layout change that breaks this fails the build here.
  $pythonExe = Join-Path $pythonDir "python.exe"
  $probe = "import PIL, numpy, win32gui, uiautomation, comtypes, observer.config; print('bundled runtime OK')"
  $probeOutput = & $pythonExe -c $probe 2>&1
  if ($LASTEXITCODE -ne 0) {
    throw "the bundled Python runtime is incomplete:`n$probeOutput"
  }
  Write-Host "bundled runtime verified: $probeOutput"
}

"staged $($files.Count + 1) files into $stage"
if ($bundleComponents.Count -gt 0) {
  "staged $($bundleComponents.Count) bundled runtime artifacts"
}
