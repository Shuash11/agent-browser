param(
  [switch]$PreflightOnly
)

function Resolve-AgentBrowserRoot {
  param(
    [string]$ScriptRoot
  )

  $resolvedScriptRoot = [System.IO.Path]::GetFullPath($ScriptRoot)

  # The NSIS installer records its selected install root here. Prefer that
  # root when it contains the installed executable, while keeping registry
  # access read-only and allowing failures to fall through safely.
  try {
    $registryInstallDir = Get-ItemProperty -LiteralPath 'HKCU:\Software\AgentBrowser' -Name 'InstallDir' -ErrorAction Stop
    $registryRootValue = [string]$registryInstallDir.InstallDir
    if (-not [string]::IsNullOrWhiteSpace($registryRootValue) -and [System.IO.Path]::IsPathRooted($registryRootValue)) {
      $registryRoot = [System.IO.Path]::GetFullPath($registryRootValue)
      $registryExecutable = Join-Path $registryRoot "target\release\agent-browser.exe"
      if (Test-Path -LiteralPath $registryExecutable -PathType Leaf) {
        return $registryRoot
      }
    }
  } catch {
    # A missing key, denied read, or invalid value falls through to the
    # default installation and then the development checkout.
  }

  if (-not [string]::IsNullOrWhiteSpace($env:LOCALAPPDATA)) {
    $installedRoot = [System.IO.Path]::GetFullPath((Join-Path $env:LOCALAPPDATA "Programs\Agent Browser"))
    $installedExecutable = Join-Path $installedRoot "target\release\agent-browser.exe"
    if (Test-Path -LiteralPath $installedExecutable -PathType Leaf) {
      return $installedRoot
    }
  }
  return $resolvedScriptRoot
}

function Get-AgentBrowserModeArgument {
  param(
    [string]$CommandLine
  )

  if ([string]::IsNullOrWhiteSpace($CommandLine)) { return $null }

  # The executable token is the first token in CommandLine. Only inspect the
  # token immediately after it so an "mcp" directory in the executable path
  # cannot be mistaken for the executable's mode argument.
  $text = $CommandLine.TrimStart()
  if ($text[0] -eq '"') {
    $closingQuote = $text.IndexOf('"', 1)
    if ($closingQuote -lt 0) { return $null }
    $remainder = $text.Substring($closingQuote + 1)
  } else {
    $separator = $text.IndexOfAny([char[]]@(' ', "`t"))
    if ($separator -lt 0) { return $null }
    $remainder = $text.Substring($separator + 1)
  }

  $remainder = $remainder.TrimStart()
  if ($remainder.Length -eq 0) { return $null }
  if ($remainder[0] -eq '"') {
    $closingQuote = $remainder.IndexOf('"', 1)
    if ($closingQuote -lt 0) { return $remainder.Substring(1) }
    return $remainder.Substring(1, $closingQuote - 1)
  }

  $separator = $remainder.IndexOfAny([char[]]@(' ', "`t"))
  if ($separator -lt 0) { return $remainder }
  return $remainder.Substring(0, $separator)
}

function Get-AgentBrowserProcessState {
  $gui = @()
  $mcp = @()
  $queryOk = $false
  $queryError = $null
  $processes = @()

  try {
    $processes = @(Get-CimInstance Win32_Process -Filter "name='agent-browser.exe'" -ErrorAction Stop)
    $queryOk = $true
  } catch {
    $queryError = $_.Exception.Message
  }

  if ($queryOk) {
    foreach ($process in $processes) {
      $mode = Get-AgentBrowserModeArgument -CommandLine $process.CommandLine
      if ($null -eq $mode) {
        $gui += $process
      } elseif ($mode -ceq 'mcp') {
        $mcp += $process
      } elseif ($mode -ceq 'update-check' -or $mode -ceq 'update-download') {
        # These are the other exact helper modes in src/main.rs.
      } else {
        # src/main.rs starts the GUI for every unrecognized mode token.
        $gui += $process
      }
    }
  }

  return [pscustomobject]@{
    QueryOk = $queryOk
    QueryError = $queryError
    GuiCount = $gui.Count
    McpCount = $mcp.Count
  }
}

function Resolve-StagedInstaller {
  param(
    [string]$PendingDirectory,
    [string]$InstallerName
  )

  if ([string]::IsNullOrWhiteSpace($InstallerName)) { return $null }
  if ($InstallerName -eq '.' -or $InstallerName -eq '..') { return $null }
  if ([System.IO.Path]::GetFileName($InstallerName) -ne $InstallerName) { return $null }
  if ($InstallerName.IndexOfAny([System.IO.Path]::GetInvalidFileNameChars()) -ge 0) { return $null }

  $candidate = [System.IO.Path]::GetFullPath((Join-Path $PendingDirectory $InstallerName))
  $pendingPrefix = [System.IO.Path]::GetFullPath($PendingDirectory).TrimEnd('\') + '\'
  if (-not $candidate.StartsWith($pendingPrefix, [System.StringComparison]::OrdinalIgnoreCase)) {
    return $null
  }
  return $candidate
}

function Test-StagedInstallerHash {
  param(
    [string]$InstallerPath,
    [string]$ExpectedHash
  )

  if ([string]::IsNullOrWhiteSpace($InstallerPath)) { return $false }
  if ($ExpectedHash -notmatch '^[0-9A-Fa-f]{64}$') { return $false }
  if (-not (Test-Path -LiteralPath $InstallerPath -PathType Leaf)) { return $false }

  try {
    $actualHash = (Get-FileHash -LiteralPath $InstallerPath -Algorithm SHA256).Hash
    return [string]::Equals($actualHash, $ExpectedHash, [System.StringComparison]::OrdinalIgnoreCase)
  } catch {
    return $false
  }
}

function Get-RequiredMarkerString {
  param(
    $Marker,
    [string]$Name
  )

  $property = $Marker.PSObject.Properties[$Name]
  if ($null -eq $property -or $property.Value -isnot [string]) { return $null }
  if ([string]::IsNullOrWhiteSpace($property.Value)) { return $null }
  return $property.Value
}

function Read-PendingUpdate {
  param(
    [string]$PendingMarker,
    [string]$PendingDirectory
  )

  $pending = [pscustomobject]@{
    Exists = $false
    SchemaValid = $false
    Version = $null
    InstallerName = $null
    InstallerPath = $null
    HashOk = $false
  }

  if (-not (Test-Path -LiteralPath $PendingMarker -PathType Leaf)) { return $pending }
  $pending.Exists = $true

  try {
    $rawMarker = [string](Get-Content -LiteralPath $PendingMarker -Raw)
    $trimmedMarker = $rawMarker.Trim()
    if (-not $trimmedMarker.StartsWith('{') -or -not $trimmedMarker.EndsWith('}')) {
      throw 'Pending marker must be a JSON object.'
    }
    $marker = $trimmedMarker | ConvertFrom-Json
    if ($marker -isnot [pscustomobject]) { throw 'Pending marker must be a JSON object.' }

    $version = Get-RequiredMarkerString -Marker $marker -Name 'version'
    $installerName = Get-RequiredMarkerString -Marker $marker -Name 'installer'
    $expectedHash = Get-RequiredMarkerString -Marker $marker -Name 'sha256'
    if ($null -eq $version -or $null -eq $installerName -or $null -eq $expectedHash) {
      throw 'Pending marker requires non-empty string version, installer, and sha256 fields.'
    }

    $installerPath = Resolve-StagedInstaller -PendingDirectory $PendingDirectory -InstallerName $installerName
    if ($null -eq $installerPath) { throw 'Pending marker installer must be a leaf file name.' }
    if ($expectedHash -notmatch '^[0-9A-Fa-f]{64}$') { throw 'Pending marker sha256 must be a SHA-256 hex digest.' }

    $pending.SchemaValid = $true
    $pending.Version = $version
    $pending.InstallerName = $installerName
    $pending.InstallerPath = $installerPath
    $pending.HashOk = Test-StagedInstallerHash -InstallerPath $installerPath -ExpectedHash $expectedHash
  } catch {
    $pending.SchemaValid = $false
    $pending.Version = $null
    $pending.InstallerName = $null
    $pending.InstallerPath = $null
    $pending.HashOk = $false
  }

  return $pending
}

function Invoke-PendingInstaller {
  param(
    [string]$InstallerPath,
    [string]$InstallRoot
  )

  try {
    $startInfo = New-Object System.Diagnostics.ProcessStartInfo
    $startInfo.FileName = $InstallerPath
    $startInfo.Arguments = '/S /D="{0}"' -f $InstallRoot
    $startInfo.UseShellExecute = $false
    $startInfo.CreateNoWindow = $true

    $process = [System.Diagnostics.Process]::Start($startInfo)
    if ($null -eq $process) { throw 'The installer process could not be created.' }
    $process.WaitForExit()
    return [pscustomobject]@{
      ExitCode = $process.ExitCode
      Error = $null
    }
  } catch {
    return [pscustomobject]@{
      ExitCode = $null
      Error = $_.Exception.Message
    }
  }
}

function Remove-StagedPendingFiles {
  param(
    [string]$PendingMarker,
    [string]$InstallerPath
  )

  $markerRemoved = $false
  $installerRemoved = $false
  $markerError = $null
  $installerError = $null

  try {
    if (Test-Path -LiteralPath $PendingMarker) {
      Remove-Item -LiteralPath $PendingMarker -Force -ErrorAction Stop
    }
  } catch {
    $markerError = $_.Exception.Message
  }
  $markerRemoved = -not (Test-Path -LiteralPath $PendingMarker)

  # Delete the marker first. If that fails, keep the installer so the marker
  # never references a file that has already been deleted.
  if ($markerRemoved) {
    try {
      if (Test-Path -LiteralPath $InstallerPath) {
        Remove-Item -LiteralPath $InstallerPath -Force -ErrorAction Stop
      }
    } catch {
      $installerError = $_.Exception.Message
    }
    $installerRemoved = -not (Test-Path -LiteralPath $InstallerPath)
  }

  return [pscustomobject]@{
    Complete = ($markerRemoved -and $installerRemoved)
    MarkerRemoved = $markerRemoved
    InstallerRemoved = $installerRemoved
    MarkerError = $markerError
    InstallerError = $installerError
  }
}

$root = Resolve-AgentBrowserRoot -ScriptRoot $PSScriptRoot
$pendingDir = Join-Path $root "data\pending"
$pendingMarker = Join-Path $pendingDir "pending-update.json"
$exe = Join-Path $root "target\release\agent-browser.exe"

$processState = Get-AgentBrowserProcessState
$pending = Read-PendingUpdate -PendingMarker $pendingMarker -PendingDirectory $pendingDir
$installDeferred = $pending.Exists -and $pending.SchemaValid -and $pending.HashOk -and $processState.QueryOk -and ($processState.GuiCount -eq 0) -and ($processState.McpCount -gt 0)

if ($PreflightOnly) {
  $runningGui = $null
  $runningMcp = $null
  if ($processState.QueryOk) {
    $runningGui = ($processState.GuiCount -gt 0)
    $runningMcp = ($processState.McpCount -gt 0)
  }
  [pscustomobject]@{
    runningGui = $runningGui
    runningMcp = $runningMcp
    processQueryOk = $processState.QueryOk
    pending = $pending.Exists
    pendingVersion = $pending.Version
    hashOk = $pending.HashOk
    installDeferred = $installDeferred
  } | ConvertTo-Json -Compress
  exit 0
}

# Hidden shortcuts need an actionable failure to remain visible. UI assembly
# initialization happens only after the side-effect-free preflight early return.
Add-Type -AssemblyName System.Windows.Forms

function Show-AgentBrowserError {
  param(
    [string]$Message
  )

  [void][System.Windows.Forms.MessageBox]::Show(
    $Message,
    'Agent Browser',
    [System.Windows.Forms.MessageBoxButtons]::OK,
    [System.Windows.Forms.MessageBoxIcon]::Error
  )
}

if (-not $processState.QueryOk) {
  $detail = if ($null -ne $processState.QueryError) { $processState.QueryError } else { 'unknown process-query error' }
  Show-AgentBrowserError "Agent Browser could not check whether it is already running ($detail). Nothing was installed or started."
  exit 1
}

if ($processState.GuiCount -gt 0) {
  Write-Output "Agent Browser is already running. Nothing was started."
  exit 0
}

if ($pending.Exists) {
  if (-not $pending.SchemaValid) {
    Show-AgentBrowserError "The pending Agent Browser update marker is invalid. The pending files were kept and no installer was run."
  } elseif (-not $pending.HashOk) {
    Show-AgentBrowserError "The pending Agent Browser update did not match its SHA-256. The pending files were kept and no installer was run."
  } elseif ($installDeferred) {
    # MCP bridges can keep the installed executable locked. Keep the staged
    # update untouched and retry it on a later start after the bridges exit.
  } else {
    $installResult = Invoke-PendingInstaller -InstallerPath $pending.InstallerPath -InstallRoot $root
    if ($installResult.ExitCode -eq 0) {
      $cleanup = Remove-StagedPendingFiles -PendingMarker $pendingMarker -InstallerPath $pending.InstallerPath
      if ($cleanup.Complete) {
        Write-Output "Pending Agent Browser update installed."
      } elseif (-not $cleanup.MarkerRemoved) {
        Show-AgentBrowserError "The Agent Browser update installed, but its pending marker could not be removed. The staged installer was kept so the marker still refers to an existing file."
      } elseif (-not $cleanup.InstallerRemoved) {
        Show-AgentBrowserError "The Agent Browser update installed and its pending marker was removed, but the staged installer could not be removed. No pending marker remains."
      } else {
        Show-AgentBrowserError "The Agent Browser update installed, but its staged files could not be fully removed."
      }
    } else {
      $detail = if ($null -ne $installResult.Error) { $installResult.Error } else { "exit code $($installResult.ExitCode)" }
      Show-AgentBrowserError "The pending Agent Browser update could not be installed ($detail). The pending files were kept."
    }
  }
}

if (-not (Test-Path -LiteralPath $exe -PathType Leaf)) {
  Show-AgentBrowserError "Agent Browser executable not found: $exe"
  exit 1
}

try {
  $started = Start-Process -FilePath $exe -PassThru -ErrorAction Stop
  if ($null -eq $started -or $started.Id -le 0) {
    throw 'The Agent Browser process could not be confirmed.'
  }
  exit 0
} catch {
  Show-AgentBrowserError "Agent Browser could not be started: $($_.Exception.Message)"
  exit 1
}
