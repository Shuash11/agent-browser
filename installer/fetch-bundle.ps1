<#
.SYNOPSIS
  Download and verify the third-party artifacts bundled with the installer.

.DESCRIPTION
  Reads installer/bundle-manifest.json, downloads every pinned artifact into
  the cache directory, and verifies its SHA-256 before the file is accepted.
  A cached artifact with a matching hash is reused, so the script is safe to
  run repeatedly and costs nothing on a warm cache.

  The cache is deliberately separate from the staging directory: staging is a
  clean rebuild on every release, while the cache survives between builds.

.EXAMPLE
  powershell -ExecutionPolicy Bypass -File installer/fetch-bundle.ps1
#>
param(
  [string]$Cache = "",
  [switch]$VerifyOnly
)

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
$manifestPath = Join-Path $PSScriptRoot "bundle-manifest.json"
if ([string]::IsNullOrWhiteSpace($Cache)) {
  $Cache = Join-Path $PSScriptRoot "cache"
}
if (-not (Test-Path $manifestPath)) { throw "bundle manifest missing: $manifestPath" }

function Get-Sha256([string]$Path) {
  (Get-FileHash -Path $Path -Algorithm SHA256).Hash.ToLowerInvariant()
}

$manifest = Get-Content $manifestPath -Raw | ConvertFrom-Json
$components = @($manifest.components)
if ($components.Count -eq 0) { throw "bundle manifest lists no components" }

if (-not $VerifyOnly) {
  New-Item -ItemType Directory -Force -Path $Cache | Out-Null
}

$results = @()
foreach ($component in $components) {
  $fileName = [System.IO.Path]::GetFileName(([Uri]$component.url).AbsolutePath)
  if ([string]::IsNullOrWhiteSpace($fileName)) { throw "cannot derive a file name for $($component.id)" }
  $target = Join-Path $Cache $fileName

  if (Test-Path $target) {
    $hash = Get-Sha256 $target
    if ($hash -eq $component.sha256) {
      $results += "cached  $($component.id)  $fileName"
      continue
    }
    Write-Warning "$($component.id): cached file has the wrong hash, downloading again"
    Remove-Item $target -Force
  }

  if ($VerifyOnly) { throw "$($component.id): not present in the cache ($fileName)" }

  Write-Host "downloading $($component.id) from $($component.url)"
  # A temporary file keeps a half-finished download from being mistaken for a
  # good one if the connection drops mid-transfer.
  $temp = "$target.download"
  if (Test-Path $temp) { Remove-Item $temp -Force }
  Invoke-WebRequest -Uri $component.url -OutFile $temp -UseBasicParsing

  $hash = Get-Sha256 $temp
  if ($hash -ne $component.sha256) {
    Remove-Item $temp -Force
    throw "$($component.id): checksum mismatch`n  expected $($component.sha256)`n  actual   $hash"
  }
  Move-Item $temp $target -Force
  $results += "fetched $($component.id)  $fileName"
}

$results | ForEach-Object { Write-Host $_ }
"verified $($components.Count) bundled artifacts in $Cache"
