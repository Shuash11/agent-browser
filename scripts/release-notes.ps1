<#
.SYNOPSIS
  Build the GitHub release notes for a tag.

.DESCRIPTION
  The release notes used to be a fixed string inside the release workflow,
  so every release published the same text and described changes that were
  not in that release. This script builds the notes from the commits
  between the previous tag and the given tag, so the published notes always
  describe the release that is actually shipping.

  A stable section about what the installer contains is kept at the end,
  because that does not change from release to release.

  This file must stay ASCII. Windows PowerShell 5.1 reads .ps1 files as
  ANSI, and a non-ASCII character inside a string literal corrupts the
  line it sits on.

.EXAMPLE
  powershell -ExecutionPolicy Bypass -File scripts/release-notes.ps1 -Tag v0.7.1 -OutFile release-notes.md
#>
param(
  [Parameter(Mandatory = $true)][string]$Tag,
  [Parameter(Mandatory = $true)][string]$OutFile
)

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot

if (-not (Test-Path (Join-Path $root ".git"))) {
  throw "release-notes.ps1 must run inside the repository (looked in $root)"
}

# Git is run through a helper because Windows PowerShell turns a native
# command's stderr into a terminating error whenever
# $ErrorActionPreference is "Stop". A missing previous tag is a normal
# situation, not a failure, so the exit code is checked instead.
function Invoke-Git {
  param([string[]]$Arguments)
  $saved = $ErrorActionPreference
  $ErrorActionPreference = "Continue"
  try {
    $output = & git -C $root @Arguments 2>$null
    return [pscustomobject]@{
      ExitCode = $LASTEXITCODE
      Lines    = @($output)
    }
  } finally {
    $ErrorActionPreference = $saved
  }
}

# --- find the previous release tag ------------------------------------------
# The tag's parent is used rather than the tag itself, so "describe" finds
# the tag that came before this one instead of the tag being described.
$previous = $null
$described = Invoke-Git @("describe", "--tags", "--abbrev=0", "$Tag^")
if ($described.ExitCode -eq 0 -and $described.Lines.Count -gt 0 -and
    -not [string]::IsNullOrWhiteSpace($described.Lines[0])) {
  $previous = $described.Lines[0].Trim()
}

$range = if ($previous) { "$previous..$Tag" } else { $Tag }

# --- build the changelog from the commits ------------------------------------
$changelog = @()
$log = Invoke-Git @("log", $range, "--no-merges", "--pretty=format:%s (%h)")
if ($log.ExitCode -ne 0) {
  throw "could not read the commit log for $range"
}
foreach ($commit in $log.Lines) {
  if ([string]::IsNullOrWhiteSpace($commit)) { continue }
  # The version bump is release mechanics, not a change a user would make.
  if ($commit -match '^chore\(release\):') { continue }
  $changelog += "- $commit"
}

# --- assemble the notes ------------------------------------------------------
$lines = @()
$lines += "Agent Browser $Tag"
$lines += ""
if ($changelog.Count -gt 0) {
  $lines += "What's changed:"
  $lines += $changelog
} else {
  $lines += "This release contains maintenance changes only."
}
$lines += ""
$lines += "What ships in the installer:"
$lines += "- The agent-browser MCP server (the app itself)."
$lines += "- The Visual Observer MCP server, together with a private Python runtime and its dependencies, so it works on a machine with no Python installed."
$lines += "- The llama.cpp runtime for the optional local model, which you supply yourself."
$lines += "- The agent harness (OpenCode) and LLM model weights are not bundled; install the harness you want to use."
$lines += ""
$lines += "Every browser_* MCP tool remains available. The default Agent Browser config uses the model and provider already configured in your harness."
$lines += ""
$lines += "The app's own instructions for embedded agents (HARNESS.md) are installed alongside AGENTS.md and the OpenCode configs, so an agent started from the app directory knows how to drive the browser."
$lines += ""
$lines += "Prerequisites: Windows 11, WebView2, and an agent harness on PATH (OpenCode is the one this app is built against). Optional NVIDIA profile use requires NVIDIA_API_KEY."

$text = $lines -join "`n"

$outPath = if ([System.IO.Path]::IsPathRooted($OutFile)) {
  $OutFile
} else {
  Join-Path $root $OutFile
}
$outDir = Split-Path -Parent $outPath
if (-not (Test-Path $outDir)) {
  New-Item -ItemType Directory -Force -Path $outDir | Out-Null
}
# UTF-8 without a BOM, so the notes do not start with an invisible character.
[System.IO.File]::WriteAllText($outPath, $text + "`n", (New-Object System.Text.UTF8Encoding($false)))

Write-Host "release notes written to $outPath"
if ($previous) {
  Write-Host "changelog range: $range"
} else {
  Write-Host "changelog range: $Tag (no previous tag found)"
}
Write-Host $text
