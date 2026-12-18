"""~/.voxis holds the brain's control socket, so it must stay private (0700)."""

import ntpath
import subprocess
import sys

import pytest

from voxis import _win32
from voxis.server import socket_path
from voxis.tasks import TaskStore


def mode(path):
    return path.stat().st_mode & 0o777


def is_private(path):
    if sys.platform == "win32":
        return _win32.acl_access(path) == (True, False, False)
    return mode(path) == 0o700


@pytest.fixture
def home(tmp_path, monkeypatch):
    if sys.platform == "win32":
        _win32.set_private_acl(tmp_path)
    monkeypatch.setenv("HOME", str(tmp_path))
    monkeypatch.setenv("USERPROFILE", str(tmp_path))
    return tmp_path


def test_task_store_creates_a_private_data_dir(home):
    TaskStore(home / ".voxis" / "tasks.sqlite").close()
    assert is_private(home / ".voxis")


def test_cli_then_brain_works_on_a_fresh_home(home):
    # Check Windows home resolution even on POSIX runners.
    assert ntpath.expanduser("~") == str(home)
    TaskStore(home / ".voxis" / "tasks.sqlite").close()
    endpoint = "control-8765.json" if sys.platform == "win32" else "control-8765.sock"
    assert socket_path(8765) == home / ".voxis" / endpoint


def test_brain_tightens_a_dir_others_could_only_read(home):
    d = home / ".voxis"
    if sys.platform == "win32":
        d.mkdir()
        _win32.set_private_acl(d)
        subprocess.run(["icacls", str(d), "/grant", "*S-1-5-32-545:(OI)(CI)R"], check=True, capture_output=True)
    else:
        d.mkdir(mode=0o755)
        d.chmod(0o755)
    socket_path(8765)
    assert is_private(d)


@pytest.mark.parametrize("unsafe", [0o775, 0o777, 0o757])
def test_brain_still_refuses_a_dir_others_could_write(home, unsafe):
    d = home / ".voxis"
    d.mkdir()
    if sys.platform == "win32":
        _win32.set_private_acl(d)
        sid = "*S-1-1-0" if unsafe == 0o777 else "*S-1-5-32-545"
        subprocess.run(["icacls", str(d), "/grant", f"{sid}:(OI)(CI)W"], check=True, capture_output=True)
    else:
        d.chmod(unsafe)
    with pytest.raises(PermissionError):
        socket_path(8765)
    if sys.platform == "win32":
        assert _win32.acl_access(d)[2] is True
    else:
        assert mode(d) == unsafe
