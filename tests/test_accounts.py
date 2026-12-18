"""Agent CLIs signed in on this computer, with fake CLIs in a throwaway home.

No real codex, claude or agy runs: PATH is empty and the fakes sit in the home's
~/.local/bin, which is searched first. Each fake is a tiny shell script."""

from __future__ import annotations

import os
import stat
import subprocess
import sys
import time
from pathlib import Path

import pytest

from voxis import _win32, accounts
from voxis.cli import agent_accounts_check


@pytest.fixture
def home(tmp_path: Path) -> Path:
    if sys.platform == "win32":
        _win32.set_private_acl(tmp_path)
    bin_dir = tmp_path / ".local/bin"
    bin_dir.mkdir(parents=True)
    if sys.platform == "win32":
        _win32.set_private_acl(bin_dir)
    return tmp_path


def fake(home: Path, name: str, script: str, *, win_py: str | None = None) -> None:
    bin_dir = home / ".local/bin"
    if sys.platform == "win32":
        py_file = bin_dir / f"_{name}.py"
        if win_py is None:
            raise AssertionError(f"Windows test script required for {name}: {script!r}")
        py_file.write_text(win_py, encoding="utf-8")
        p = bin_dir / f"{name}.cmd"
        base_py = getattr(sys, "_base_executable", sys.executable)
        p.write_text(f'@echo off\r\n"{base_py}" "{py_file}" %*\r\n', encoding="utf-8")
        _win32.set_private_acl(py_file)
        _win32.set_private_acl(p)
        return
    p = bin_dir / name
    p.write_text("#!/bin/sh\n" + script + "\n")
    p.chmod(0o755)


def by_id(cli_id: str) -> accounts.AgentCLI:
    return next(c for c in accounts.CLIS if c.id == cli_id)


def only(*ids: str) -> tuple[accounts.AgentCLI, ...]:
    return tuple(by_id(i) for i in ids)


def detect(home: Path, clis=accounts.CLIS, timeout: float = 3, **env: str) -> dict[str, str]:
    base = {"HOME": str(home), "PATH": ""}
    if sys.platform == "win32":
        for k in ("SYSTEMROOT", "WINDIR", "COMSPEC", "PATHEXT"):
            if k in os.environ:
                base[k] = os.environ[k]
    return accounts.detect(clis, env={**base, **env}, home=home, timeout=timeout)


def test_signed_in_signed_out_and_missing(home):
    fake(
        home,
        "codex",
        '[ "$1 $2" = "login status" ] && echo "Logged in using ChatGPT" && exit 0; exit 9',
        win_py='import sys\nif sys.argv[1:3] == ["login", "status"]: print("Logged in using ChatGPT"); sys.exit(0)\nsys.exit(9)\n',
    )
    fake(
        home,
        "claude",
        '[ "$1 $2" = "auth status" ] || exit 9; echo \'{"loggedIn": false}\'',
        win_py='import sys\nif sys.argv[1:3] != ["auth", "status"]: sys.exit(9)\nprint(\'{"loggedIn": false}\')\n',
    )
    # Only fakes under this home may be found: skip agy (a real one may be installed).
    found = detect(home, only("codex", "claude"))
    assert found == {"codex": accounts.SIGNED_IN, "claude": accounts.SIGNED_OUT}


def test_missing_cli(home, monkeypatch):
    # Nothing under this home, and the usual system folders hidden: not found.
    monkeypatch.setattr(accounts.chatgpt, "_candidate_dirs", lambda h: [str(h / ".local/bin")])
    assert detect(home) == {c.id: accounts.MISSING for c in accounts.CLIS}


def test_every_status_command(home, monkeypatch):
    monkeypatch.setattr(accounts.chatgpt, "_candidate_dirs", lambda h: [str(h / ".local/bin")])
    fake(
        home,
        "codex",
        'echo "Logged in using an API key - sk-***"',
        win_py='print("Logged in using an API key - sk-***")\n',
    )
    fake(
        home,
        "claude",
        '[ "$1 $2" = "auth status" ] || exit 9; echo \'note\'; echo \'{"loggedIn": true, "subscriptionType": "max"}\'',
        win_py='import sys\nif sys.argv[1:3] != ["auth", "status"]: sys.exit(9)\nprint("note")\nprint(\'{"loggedIn": true, "subscriptionType": "max"}\')\n',
    )
    fake(
        home,
        "agy",
        '[ "$1 $2" = "login --status" ] && exit 0; exit 1',
        win_py='import sys\nsys.exit(0 if sys.argv[1:3] == ["login", "--status"] else 1)\n',
    )
    found = detect(home)
    assert found == {"codex": accounts.API_KEY_ONLY, "claude": accounts.SIGNED_IN, "antigravity": accounts.SIGNED_IN}
    lines = accounts.summary(found)
    assert not any("max" in line or "sk-" in line for line in lines)  # only categories
    assert "Anthropic API key" in lines[1]


def test_a_hanging_cli_times_out_without_holding_up_the_others(home, monkeypatch):
    monkeypatch.setattr(accounts.chatgpt, "_candidate_dirs", lambda h: [str(h / ".local/bin")])
    fake(home, "codex", "exec sleep 30", win_py="import time; time.sleep(30)\n")
    fake(
        home,
        "claude",
        "sleep 30 &\nwait",  # leaves a child holding the pipe
        win_py="import subprocess, sys; p = subprocess.Popen([sys.executable, '-c', 'import time; time.sleep(30)']); p.wait()\n",
    )
    fake(home, "agy", "exit 0", win_py="import sys; sys.exit(0)\n")
    # Each probe has its own timeout. 4 s leaves the fast CLI room to start
    # on a loaded machine (at 1 s, `exit 0` itself timed out under load),
    # while the two hanging ones run past it either way.
    timeout = 4
    start = time.monotonic()
    found = detect(home, timeout=timeout)
    took = time.monotonic() - start
    assert found == {"codex": accounts.TIMED_OUT, "claude": accounts.TIMED_OUT, "antigravity": accounts.SIGNED_IN}
    # In turn, the two hanging probes alone would take 2 x timeout.
    assert took < 2 * timeout - 1, f"probes ran in turn or waited past the deadline: {took:.1f}s"


def test_the_child_gets_no_keys(home):
    fake(
        home,
        "claude",
        '[ -z "$ANTHROPIC_API_KEY$OPENAI_API_KEY" ] || exit 3; echo \'{"loggedIn": true}\'',
        win_py='import os, sys\nif os.environ.get("ANTHROPIC_API_KEY") or os.environ.get("OPENAI_API_KEY"): sys.exit(3)\nprint(\'{"loggedIn": true}\')\n',
    )
    found = detect(home, only("claude"), ANTHROPIC_API_KEY="sk-test", OPENAI_API_KEY="sk-test")
    assert found == {"claude": accounts.SIGNED_IN}


def test_an_untrusted_cli_is_never_run(home, monkeypatch):
    monkeypatch.setattr(accounts.chatgpt, "_candidate_dirs", lambda h: [str(h / ".local/bin")])
    marker = home / "ran"
    fake(
        home,
        "agy",
        f"touch {marker}; exit 0",
        win_py=f"import pathlib; pathlib.Path({str(marker)!r}).write_text('ran')\n",
    )
    folder = home / ".local/bin"
    if sys.platform == "win32":
        subprocess.run(["icacls", str(folder), "/grant", "*S-1-1-0:(OI)(CI)W"], check=True, capture_output=True)
        try:
            assert detect(home, only("antigravity")) == {"antigravity": accounts.MISSING}
        finally:
            _win32.set_private_acl(folder)
    else:
        folder.chmod(folder.stat().st_mode | stat.S_IWOTH)  # world-writable: anyone could swap it
        try:
            assert detect(home, only("antigravity")) == {"antigravity": accounts.MISSING}
        finally:
            folder.chmod(0o755)
    assert not marker.exists()
    # A relative or current-folder PATH entry is never searched.
    monkeypatch.chdir(folder)
    assert accounts.find(by_id("antigravity"), env={"PATH": f".{os.pathsep}bin"}, home=home / "nobody") is None


def test_classify_keeps_a_category_only():
    claude = by_id("claude").classify
    assert claude(0, '{"loggedIn": true}') == accounts.SIGNED_IN
    assert claude(0, "not json") == accounts.UNKNOWN
    assert claude(0, '{"loggedIn": "yes"}') == accounts.UNKNOWN
    assert claude(1, '{"loggedIn": true}') == accounts.SIGNED_OUT
    assert by_id("codex").classify(1, "Not logged in") == accounts.SIGNED_OUT
    assert by_id("antigravity").classify(2, "") == accounts.SIGNED_OUT


def test_doctor_lines_come_from_detect_only():
    lines = agent_accounts_check(lambda: {"codex": accounts.SIGNED_IN, "claude": accounts.MISSING})
    assert lines[0] == "ChatGPT (codex): signed in; use provider chatgpt: (no API key)"
    assert lines[1] == "Claude (claude): not found"
    assert lines[2] == "Antigravity (agy): not found"
