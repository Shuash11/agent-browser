param([string]$Source = "")

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
if ([string]::IsNullOrWhiteSpace($Source)) {
  $Source = Join-Path (Split-Path -Parent $root) "visual-observer"
}
if (-not (Test-Path (Join-Path $Source "mcp_server.py"))) {
  throw "Visual Observer source missing or incomplete: $Source"
}

$destination = Join-Path $root "visual-observer"
New-Item -ItemType Directory -Force -Path $destination | Out-Null
Get-ChildItem -Path $Source -File |
  Where-Object { $_.Name -notin @("api-token.txt", "consent.json", "observer.db") } |
  ForEach-Object { Copy-Item $_.FullName (Join-Path $destination $_.Name) -Force }

foreach ($directory in @("observer", "tests")) {
  $sourceDirectory = Join-Path $Source $directory
  if (Test-Path $sourceDirectory) {
    $destinationDirectory = Join-Path $destination $directory
    New-Item -ItemType Directory -Force -Path $destinationDirectory | Out-Null
    Copy-Item (Join-Path $sourceDirectory "*") $destinationDirectory -Recurse -Force
  }
}

Get-ChildItem -Path $destination -Recurse -Directory -Filter "__pycache__" |
  ForEach-Object { Remove-Item $_.FullName -Recurse -Force }
Get-ChildItem -Path $destination -Recurse -File -Include "*.pyc", "api-token.txt", "consent.json", "observer.db" |
  ForEach-Object { Remove-Item $_.FullName -Force }

Write-Output "Synced Visual Observer source to $destination"
