<#
.SYNOPSIS
  Windows developer task runner (companion to the Makefile for native Windows).

.EXAMPLE
  powershell -ExecutionPolicy Bypass -File scripts/windows.ps1 setup
  powershell -ExecutionPolicy Bypass -File scripts/windows.ps1 test
  powershell -ExecutionPolicy Bypass -File scripts/windows.ps1 app -Release
  powershell -ExecutionPolicy Bypass -File scripts/windows.ps1 msi
#>
param(
  [Parameter(Position = 0)]
  [ValidateSet("help", "setup", "build", "app", "selftest", "doctor", "test-brain", "test-clients", "test-e2e", "check", "test", "msi")]
  [string] $Task = "help",
  [switch] $Release
)

$ErrorActionPreference = "Stop"
Set-StrictMode -Version Latest

$Root = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot "..")).Path
$CargoToml = Join-Path $Root "clients\Cargo.toml"
$VenvPy = Join-Path $Root ".venv\Scripts\python.exe"

foreach ($ExtraBin in @((Join-Path $env:USERPROFILE ".cargo\bin"), (Join-Path $env:LOCALAPPDATA "Microsoft\dotnet"))) {
  if ((Test-Path -LiteralPath $ExtraBin) -and (($env:Path -split ";") -notcontains $ExtraBin)) {
    $env:Path = "$ExtraBin;$env:Path"
  }
}
if (-not $env:DOTNET_ROOT) {
  $DotnetCmd = Get-Command dotnet -ErrorAction SilentlyContinue
  if ($DotnetCmd) { $env:DOTNET_ROOT = Split-Path -Parent $DotnetCmd.Source }
}
if (-not (Get-Command uv -ErrorAction SilentlyContinue)) {
  $UvPkg = Get-ChildItem -LiteralPath (Join-Path $env:LOCALAPPDATA "Microsoft\WinGet\Packages") -Directory -Filter "astral-sh.uv*" -ErrorAction SilentlyContinue | Select-Object -First 1
  if ($UvPkg -and (Test-Path -LiteralPath (Join-Path $UvPkg.FullName "uv.exe"))) {
    $env:Path = "$($UvPkg.FullName);$env:Path"
  }
}

$CargoTarget = if ($env:CARGO_TARGET_DIR) {
  if ([IO.Path]::IsPathRooted($env:CARGO_TARGET_DIR)) { $env:CARGO_TARGET_DIR } else { Join-Path $Root $env:CARGO_TARGET_DIR }
} else {
  Join-Path $Root "clients\target"
}
$ProfileDir = if ($Release) { "release" } else { "debug" }

function Require-Venv {
  if (-not (Test-Path -LiteralPath $VenvPy)) {
    throw "Missing .venv ($VenvPy). Run: powershell -ExecutionPolicy Bypass -File scripts\install.ps1 -BrainOnly"
  }
  $env:VOXIS_PYTHON = $VenvPy
}

function Invoke-Checked([string] $Exe, [string[]] $ArgList) {
  & $Exe @ArgList
  if ($LASTEXITCODE -ne 0) { throw "Command failed ($LASTEXITCODE): $Exe $($ArgList -join ' ')" }
}

function Invoke-Build {
  $Args = @("build", "--locked", "--manifest-path", $CargoToml, "-p", "voxis-windows", "--bin", "voxis-windows", "--bin", "voxis-app")
  if ($Release) { $Args += "--release" }
  Invoke-Checked "cargo" $Args
}

function Invoke-BrainTests {
  Require-Venv
  Push-Location -LiteralPath $Root
  try {
    Invoke-Checked $VenvPy @("-m", "pytest", "-p", "no:cacheprovider", "--ignore=tests/test_bundle_signing.py")
  } finally {
    Pop-Location
  }
}

function Invoke-ClientTests {
  Require-Venv
  foreach ($Pkg in @("voxis-protocol", "voxis-client-core", "voxis-windows", "voxis-pycompat", "voxis-lines")) {
    Invoke-Checked "cargo" @("test", "--locked", "--manifest-path", $CargoToml, "-p", $Pkg)
  }
}

function Invoke-E2eTests {
  Require-Venv
  $OldE2e = $env:VOXIS_WINDOWS_E2E
  $env:VOXIS_WINDOWS_E2E = "1"
  try {
    $Tests = @(
      "full_screen_capture_sends_the_primary_display",
      "private_background_session_types_and_presses_through_ui_automation",
      "the_hooks_see_the_users_escape_twice_and_ignore_the_agents",
      "drive_holds_are_tracked_released_and_kept_on_the_target",
      "secure_mask_redacts_fixture_password_field"
    )
    foreach ($Name in $Tests) {
      Invoke-Checked "cargo" @("test", "--locked", "--manifest-path", $CargoToml, "-p", "voxis-windows", "--test", "e2e_windows", "--", "--exact", $Name, "--test-threads=1")
    }
  } finally {
    if ($null -eq $OldE2e) { Remove-Item Env:VOXIS_WINDOWS_E2E -ErrorAction SilentlyContinue } else { $env:VOXIS_WINDOWS_E2E = $OldE2e }
  }
}

function Invoke-Checks {
  Require-Venv
  Push-Location -LiteralPath $Root
  try {
    $RuffExe = Join-Path $Root ".venv\Scripts\ruff.exe"
    if (Test-Path -LiteralPath $RuffExe) {
      Invoke-Checked $RuffExe @("check", "src/voxis", "tests", "scripts")
    } elseif (Get-Command ruff -ErrorAction SilentlyContinue) {
      Invoke-Checked "ruff" @("check", "src/voxis", "tests", "scripts")
    } elseif (Get-Command uv -ErrorAction SilentlyContinue) {
      Invoke-Checked "uv" @("tool", "run", "ruff", "check", "src/voxis", "tests", "scripts")
    } else {
      Invoke-Checked $VenvPy @("-m", "ruff", "check", "src/voxis", "tests", "scripts")
    }
    foreach ($Cmd in @("pins", "conflicts", "workflows", "leaks")) {
      Invoke-Checked $VenvPy @("-I", (Join-Path $Root "scripts\ci\gate.py"), $Cmd)
    }
    Invoke-Checked "cargo" @(
      "clippy", "--locked", "--manifest-path", $CargoToml,
      "-p", "voxis-protocol", "-p", "voxis-client-core", "-p", "voxis-windows",
      "-p", "voxis-pycompat", "-p", "voxis-lines", "--all-targets", "--", "-D", "warnings"
    )
  } finally {
    Pop-Location
  }
}

switch ($Task) {
  "help" {
    Get-Help $MyInvocation.MyCommand.Path
    Write-Host "Tasks: setup, build, app, selftest, doctor, test-brain, test-clients, test-e2e, check, test, msi"
  }
  "setup" {
    & (Join-Path $PSScriptRoot "install.ps1") -BrainOnly
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
  }
  "build" {
    Invoke-Build
  }
  "app" {
    Invoke-Build
    Start-Process -FilePath (Join-Path $CargoTarget "$ProfileDir\voxis-app.exe")
  }
  "selftest" {
    Require-Venv
    Invoke-Build
    $Dir = Join-Path $Root ".scratch\ui-selftest"
    & (Join-Path $CargoTarget "$ProfileDir\voxis-app.exe") @("--self-test", $Dir) | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "voxis-app --self-test failed ($LASTEXITCODE)" }
  }
  "doctor" {
    Require-Venv
    Invoke-Checked $VenvPy @("-m", "voxis.cli", "doctor")
    Invoke-Checked "cargo" @("run", "--locked", "--manifest-path", $CargoToml, "-p", "voxis-windows", "--bin", "voxis-windows", "--", "doctor")
  }
  "test-brain" { Invoke-BrainTests }
  "test-clients" { Invoke-ClientTests }
  "test-e2e" { Invoke-E2eTests }
  "check" { Invoke-Checks }
  "test" {
    Invoke-BrainTests
    Invoke-ClientTests
    Invoke-Checks
  }
  "msi" {
    Require-Venv
    $PrevLib = $env:LIB
    try {
      $XwinRoot = Join-Path $env:LOCALAPPDATA "xwin"
      if (-not $env:LIB -and (Test-Path -LiteralPath (Join-Path $XwinRoot "sdk\lib\um\x86_64"))) {
        $env:LIB = @(
          (Join-Path $XwinRoot "crt\lib\x86_64"),
          (Join-Path $XwinRoot "sdk\lib\ucrt\x86_64"),
          (Join-Path $XwinRoot "sdk\lib\um\x86_64")
        ) -join ";"
      }
      $HostPy = (& $VenvPy -c "import pathlib, sys; p = pathlib.Path(sys.base_prefix) / 'python.exe'; print(p if p.exists() else sys.executable)").Trim()
      & (Join-Path $Root "clients\windows\packaging\build-msi.ps1") -HostPython $HostPy
      if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
      $Ver = (& $HostPy -c "import pathlib, tomllib; print(tomllib.loads(pathlib.Path(r'$Root\pyproject.toml').read_text('utf-8'))['project']['version'])").Trim()
      $Msi = Join-Path $Root "clients\windows\packaging\out\Voxis-$Ver-x64.msi"
      Invoke-Checked $HostPy @("-I", (Join-Path $Root "scripts\ci\check_msi.py"), "tables", $Msi)
    } finally {
      if ($null -eq $PrevLib) { Remove-Item Env:LIB -ErrorAction SilentlyContinue } else { $env:LIB = $PrevLib }
    }
  }
}
