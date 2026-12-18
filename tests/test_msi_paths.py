"""Exercise the MSI staging step without a toolchain or downloads."""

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
    """Minimal PE executable so check_msi.py imports verifies it without a Rust toolchain."""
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
@pytest.mark.parametrize("checkout", ["plain", "build[2026]", "checkout with spaces"])
def test_msi_uses_literal_checkout_paths(tmp_path, checkout):
    root = tmp_path / checkout
    script = root / SCRIPT
    script.parent.mkdir(parents=True)
    repo_root = Path(__file__).resolve().parents[1]
    shutil.copyfile(repo_root / SCRIPT, script)
    checker = root / CHECK_MSI
    checker.parent.mkdir(parents=True)
    shutil.copyfile(repo_root / CHECK_MSI, checker)

    pe_bytes = _minimal_pe()
    for name in ("voxis-windows.exe", "voxis-app.exe"):
        exe = root / "clients/target/release" / name
        exe.parent.mkdir(parents=True, exist_ok=True)
        exe.write_bytes(pe_bytes)
    stage = script.parent / "out/stage"
    stage.mkdir(parents=True)
    stale = stage / "stale.txt"
    stale.touch()

    command = r"""
    $ErrorActionPreference = 'Stop'
    function cargo {
        $global:LASTEXITCODE = 0
        foreach ($n in @('voxis-windows.exe', 'voxis-app.exe')) {
            $exe = Join-Path $env:CHECKOUT "clients\target\release\$n"
            @{ reason = 'compiler-artifact'; target = @{ name = $n }; executable = $exe } |
                ConvertTo-Json -Compress
        }
    }
    function Invoke-WebRequest { throw 'stopped before download' }
    try {
        $script = Join-Path $env:CHECKOUT 'clients\windows\packaging\build-msi.ps1'
        & $script -HostPython $env:HOST_PY -PythonSha256 ('0' * 64)
    } catch {
        if ($_.Exception.Message -ne 'stopped before download') { throw }
        exit 0
    }
    exit 1
    """
    env = dict(os.environ, CHECKOUT=str(root), HOST_PY=sys.executable)
    env.pop("CARGO_TARGET_DIR", None)
    subprocess.run(
        [shutil.which("pwsh") or "powershell.exe", "-NoProfile", "-NonInteractive", "-Command", command],
        cwd=tmp_path,
        env=env,
        check=True,
        timeout=30,
    )
    assert not stale.exists()
    for name in ("voxis-windows.exe", "voxis-app.exe"):
        assert (stage / "bin" / name).read_bytes() == pe_bytes
