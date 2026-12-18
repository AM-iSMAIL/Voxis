"""The MSI build's remapping flags are temporary, even when Cargo fails."""

import os
import shutil
import struct
import subprocess
import sys
from pathlib import Path

import pytest

SCRIPT = Path("clients/windows/packaging/build-msi.ps1")
CHECK_MSI = Path("scripts/ci/check_msi.py")


def _minimal_pe(imports: tuple[str, ...] = ("kernel32.dll",)) -> bytes:
    va, raw, opt_size = 0x1000, 0x200, 240
    sec = bytearray(0x200)
    names_at = 0x100
    for i, name in enumerate(imports):
        rva = va + names_at
        sec[names_at : names_at + len(name) + 1] = name.encode("ascii") + b"\0"
        names_at += len(name) + 1
        struct.pack_into("<IIIII", sec, 20 * i, 0, 0, 0, rva, 0)
    head = bytearray(raw)
    head[:2] = b"MZ"
    struct.pack_into("<I", head, 0x3C, 0x40)
    head[0x40:0x44] = b"PE\0\0"
    struct.pack_into("<HH", head, 0x44, 0x8664, 1)
    struct.pack_into("<H", head, 0x44 + 16, opt_size)
    opt = 0x58
    struct.pack_into("<H", head, opt, 0x20B)
    dd = opt + 112
    struct.pack_into("<II", head, dd + 8, va, 20 * (len(imports) + 1))
    struct.pack_into("<8sIIII", head, opt + opt_size, b".idata", len(sec), va, len(sec), raw)
    return bytes(head + sec)


@pytest.mark.skipif(sys.platform != "win32" and not shutil.which("pwsh"), reason="needs PowerShell")
@pytest.mark.parametrize("original", [None, "-C debuginfo=2"])
@pytest.mark.parametrize("outcome", ["success", "failure", "throw"])
def test_msi_restores_rustflags(tmp_path, original, outcome):
    checkout = tmp_path / "space folder"
    repo_root = Path(__file__).resolve().parents[1]
    script = checkout / SCRIPT
    script.parent.mkdir(parents=True)
    shutil.copyfile(repo_root / SCRIPT, script)
    checker = checkout / CHECK_MSI
    checker.parent.mkdir(parents=True)
    shutil.copyfile(repo_root / CHECK_MSI, checker)

    pe_bytes = _minimal_pe()
    for name in ("voxis-windows.exe", "voxis-app.exe"):
        client = checkout / "clients/target/release" / name
        client.parent.mkdir(parents=True, exist_ok=True)
        client.write_bytes(pe_bytes)

    env = dict(os.environ, CARGO_OUTCOME=outcome, CHECKOUT=str(checkout), HOST_PY=sys.executable)
    env.pop("CARGO_TARGET_DIR", None)
    env.pop("CARGO_ENCODED_RUSTFLAGS", None)
    if original is None:
        env.pop("RUSTFLAGS", None)
    else:
        env["RUSTFLAGS"] = original

    command = r"""
    $ErrorActionPreference = 'Stop'
    $beforeFlags = $env:RUSTFLAGS
    $beforeEncoded = $env:CARGO_ENCODED_RUSTFLAGS
    function cargo {
        $global:observedEncoded = $env:CARGO_ENCODED_RUSTFLAGS
        $global:observedFlags = $env:RUSTFLAGS
        if ($env:CARGO_OUTCOME -eq 'throw') { throw 'cannot start cargo' }
        $global:LASTEXITCODE = if ($env:CARGO_OUTCOME -eq 'failure') { 1 } else { 0 }
        foreach ($n in @('voxis-windows.exe', 'voxis-app.exe')) {
            $exe = Join-Path $env:CHECKOUT "clients\target\release\$n"
            @{ reason = 'compiler-artifact'; target = @{ name = $n }; executable = $exe } |
                ConvertTo-Json -Compress
        }
    }
    function Invoke-WebRequest { throw 'stopped before download' }
    $expected = @{ success = 'stopped before download'; failure = 'cargo build failed'; throw = 'cannot start cargo' }
    try {
        & (Join-Path $env:CHECKOUT 'clients\windows\packaging\build-msi.ps1') -HostPython $env:HOST_PY -PythonSha256 ('0' * 64)
    } catch {
        if ($_.Exception.Message -ne $expected[$env:CARGO_OUTCOME]) { throw }
        $parts = $observedEncoded -split [char]0x1f
        if ($parts -notcontains 'target-feature=+crt-static') { throw "missing crt-static: $observedEncoded" }
        if (-not ($parts | Where-Object { $_ -like '--remap-path-prefix=*=voxis' })) { throw 'missing voxis remap' }
        if (-not ($parts | Where-Object { $_ -like '--remap-path-prefix=*=cargo' })) { throw 'missing cargo remap' }
        if ($null -ne $observedFlags) { throw "RUSTFLAGS should be cleared while CARGO_ENCODED_RUSTFLAGS is set" }
        if ($beforeFlags -cne $env:RUSTFLAGS) { throw 'RUSTFLAGS changed' }
        if ($beforeEncoded -cne $env:CARGO_ENCODED_RUSTFLAGS) { throw 'CARGO_ENCODED_RUSTFLAGS changed' }
        exit 0
    }
    exit 1
    """
    subprocess.run(
        [shutil.which("pwsh") or "powershell.exe", "-NoProfile", "-NonInteractive", "-Command", command],
        cwd=checkout,
        env=env,
        timeout=30,
        check=True,
    )
