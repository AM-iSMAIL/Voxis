<#
.SYNOPSIS
  From a fresh clone on Windows to a working Python brain and native Voxis client.

.EXAMPLE
  powershell -ExecutionPolicy Bypass -File scripts/install.ps1
  powershell -ExecutionPolicy Bypass -File scripts/install.ps1 -Debug -Open
#>
param(
  [switch] $Debug,
  [switch] $BrainOnly,
  [switch] $Open,
  [switch] $Help
)

$ErrorActionPreference = "Stop"
Set-StrictMode -Version Latest

if ($Help) {
  Get-Help -Full $MyInvocation.MyCommand.Path
  exit 0
}

$Root = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot "..")).Path
$Start = Get-Date

function Write-Step([string] $Message) {
  Write-Host "`n==> $Message"
}

if ($env:OS -ne "Windows_NT") {
  throw "scripts/install.ps1 runs on Windows only."
}

$Arch = [Runtime.InteropServices.RuntimeInformation]::OSArchitecture
if ($Arch -eq [Runtime.InteropServices.Architecture]::X86) {
  throw "Voxis requires 64-bit Windows."
}

Write-Step "Python brain (.venv)"
$Venv = Join-Path $Root ".venv"
$VenvPy = Join-Path $Venv "Scripts\python.exe"
$Uv = Get-Command uv -ErrorAction SilentlyContinue

function Find-SystemPython {
  foreach ($Cmd in @("python3.13", "python3.12", "python3.11", "python", "py")) {
    $Found = Get-Command $Cmd -ErrorAction SilentlyContinue
    if (-not $Found) { continue }
    $Args = if ($Cmd -eq "py") { @("-3", "-c", "import sys; print(sys.executable); sys.exit(0 if sys.version_info >= (3, 11) else 1)") }
            else { @("-c", "import sys; print(sys.executable); sys.exit(0 if sys.version_info >= (3, 11) else 1)") }
    $Out = & $Found.Source @Args 2>$null
    if ($LASTEXITCODE -eq 0 -and $Out) {
      return ($Out | Select-Object -Last 1).Trim()
    }
  }
  return $null
}

$VenvOk = $false
if (Test-Path -LiteralPath $VenvPy) {
  & $VenvPy -c "import sys; sys.exit(0 if sys.version_info >= (3, 11) else 1)" 2>$null
  if ($LASTEXITCODE -eq 0) { $VenvOk = $true }
}

if (-not $VenvOk) {
  if (Test-Path -LiteralPath $Venv) { Remove-Item -LiteralPath $Venv -Recurse -Force }
  if ($Uv) {
    & $Uv.Source venv --quiet --no-python-downloads --python ">=3.12,<3.14" $Venv 2>$null
    if ($LASTEXITCODE -ne 0) {
      & $Uv.Source venv --quiet --python ">=3.11" $Venv
      if ($LASTEXITCODE -ne 0) { throw "uv could not create .venv" }
    }
  } else {
    $SysPy = Find-SystemPython
    if (-not $SysPy) {
      throw "Python 3.11+ is missing. Install uv (https://docs.astral.sh/uv/) or Python 3.13 from python.org."
    }
    & $SysPy -m venv $Venv
    if ($LASTEXITCODE -ne 0) { throw "python -m venv failed" }
  }
}

$VerText = (& $VenvPy --version 2>&1 | Out-String).Trim()
Write-Host "    $VerText at $Venv"

& $VenvPy -c "import sys; sys.exit(0 if (3, 12) <= sys.version_info[:2] < (3, 14) else 1)" 2>$null
$TargetSpec = if ($LASTEXITCODE -eq 0) { "$Root[voice,local-stt]" } else { "$Root[voice]" }

if ($Uv) {
  & $Uv.Source pip install --quiet --python $VenvPy -e $TargetSpec
  if ($LASTEXITCODE -ne 0) { throw "uv pip install failed" }
} else {
  & $VenvPy -m pip install --quiet --disable-pip-version-check -e $TargetSpec
  if ($LASTEXITCODE -ne 0) { throw "pip install failed" }
}

& $VenvPy -m voxis.cli --version | Out-Null
if ($LASTEXITCODE -ne 0) { throw "the brain did not import; check the install output above" }
Write-Host "    brain installed (pinned dependencies)"

$Support = Join-Path $env:LOCALAPPDATA "Voxis"
New-Item -ItemType Directory -Force -Path $Support | Out-Null
$BrainJsonPath = Join-Path $Support "brain.json"
$BrainJson = [ordered]@{ python = $VenvPy; root = $Root } | ConvertTo-Json -Depth 2
[IO.File]::WriteAllText($BrainJsonPath, $BrainJson + "`n", [Text.UTF8Encoding]::new($false))
Write-Host "    recorded in $BrainJsonPath"

$ProfileName = if ($Debug) { "debug" } else { "release" }
$TargetDir = if ($env:CARGO_TARGET_DIR) {
  if ([IO.Path]::IsPathRooted($env:CARGO_TARGET_DIR)) { $env:CARGO_TARGET_DIR } else { Join-Path $Root $env:CARGO_TARGET_DIR }
} else {
  Join-Path $Root "clients\target"
}
$AppExe = Join-Path $TargetDir "$ProfileName\voxis-app.exe"

if (-not $BrainOnly) {
  Write-Step "Voxis Windows clients (Rust, $ProfileName)"
  if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
    throw "cargo is missing. Install Rust via rustup (https://rustup.rs/)."
  }
  $CargoArgs = @(
    "build", "--locked",
    "--manifest-path", (Join-Path $Root "clients\Cargo.toml"),
    "-p", "voxis-windows",
    "--bin", "voxis-windows",
    "--bin", "voxis-app"
  )
  if (-not $Debug) { $CargoArgs += "--release" }
  & cargo @CargoArgs
  if ($LASTEXITCODE -ne 0) { throw "cargo build failed" }
  Write-Host "    built $AppExe"
}

$Elapsed = [int]((Get-Date) - $Start).TotalSeconds
Write-Step "Ready in $Elapsed s"
if (-not $BrainOnly) {
  Write-Host "    $AppExe    launches tray + Command Box + overlay"
}
Write-Host "    powershell -File scripts\windows.ps1 doctor    check readiness and credentials"
Write-Host "    powershell -File scripts\windows.ps1 test      run brain + Windows client tests"

if ($Open -and -not $BrainOnly -and (Test-Path -LiteralPath $AppExe)) {
  Start-Process -FilePath $AppExe
}
