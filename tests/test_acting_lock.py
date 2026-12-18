"""One agent acts on this computer at a time (safety/acting.py, public #63
follow-up): a second live run refuses while another one holds the lock,
however it was started."""

import asyncio
import os
import subprocess
import sys
from pathlib import Path

import pytest

from voxis import cli
from voxis.safety import acting
from voxis.safety.acting import AgentActing

from test_brain import make

real_lock_path = acting.lock_path  # before the per-test fixture swaps it

HOLDER = """
import sys
from pathlib import Path
from voxis.safety import acting
acting.lock_path = lambda: Path(sys.argv[1])
with acting.acting():
    print("held", flush=True)
    sys.stdin.read()
"""


def test_a_second_holder_is_refused_and_the_lock_is_let_go():
    with acting.acting():
        with pytest.raises(AgentActing, match="Another Voxis agent is acting"):
            with acting.acting():
                pass
    with acting.acting():
        pass


def _win32_child_sync_handles(parent_pid: int) -> list[int]:
    import ctypes
    from ctypes import wintypes

    class PROCESSENTRY32W(ctypes.Structure):
        _fields_ = [
            ("dwSize", wintypes.DWORD),
            ("cntUsage", wintypes.DWORD),
            ("th32ProcessID", wintypes.DWORD),
            ("th32DefaultHeapID", ctypes.c_size_t),
            ("th32ModuleID", wintypes.DWORD),
            ("cntThreads", wintypes.DWORD),
            ("th32ParentProcessID", wintypes.DWORD),
            ("pcPriClassBase", wintypes.LONG),
            ("dwFlags", wintypes.DWORD),
            ("szExeFile", ctypes.c_wchar * 260),
        ]

    k32 = ctypes.windll.kernel32
    snap = k32.CreateToolhelp32Snapshot(0x00000002, 0)
    if snap == ctypes.c_void_p(-1).value:
        return []
    handles = []
    try:
        entry = PROCESSENTRY32W()
        entry.dwSize = ctypes.sizeof(PROCESSENTRY32W)
        if k32.Process32FirstW(snap, ctypes.byref(entry)):
            while True:
                if entry.th32ParentProcessID == parent_pid:
                    h = k32.OpenProcess(0x00100000, False, entry.th32ProcessID)
                    if h:
                        handles.append(h)
                if not k32.Process32NextW(snap, ctypes.byref(entry)):
                    break
    finally:
        k32.CloseHandle(snap)
    return handles


def test_another_process_holds_it_until_it_dies():
    holder = subprocess.Popen(
        [sys.executable, "-c", HOLDER, str(acting.lock_path())],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        text=True,
        env={**os.environ, "PYTHONPATH": str(Path(__file__).resolve().parents[1] / "src")},
    )
    child_handles: list[int] = []
    try:
        assert holder.stdout.readline().strip() == "held"
        with pytest.raises(AgentActing):
            with acting.acting():
                pass
    finally:
        if sys.platform == "win32":
            # In a uv venv sys.executable is a launcher shim wrapping python.exe;
            # snapshot child handles before taskkill and wait for kernel teardown.
            child_handles = _win32_child_sync_handles(holder.pid)
            subprocess.run(
                ["taskkill", "/T", "/F", "/PID", str(holder.pid)],
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                check=False,
                timeout=10,
            )
        holder.kill()  # no clean exit: the OS lets go of the lock
        holder.wait(10)
        if sys.platform == "win32" and child_handles:
            import ctypes

            k32 = ctypes.windll.kernel32
            for h in child_handles:
                k32.WaitForSingleObject(h, 5000)
                k32.CloseHandle(h)
    with acting.acting():
        pass


def test_the_lock_is_fixed_per_user_not_per_data_dir(tmp_path, monkeypatch):
    monkeypatch.setenv("HOME", str(tmp_path))
    monkeypatch.setenv("USERPROFILE", str(tmp_path))
    monkeypatch.setattr(Path, "home", classmethod(lambda cls: tmp_path))
    assert real_lock_path() == tmp_path / ".voxis" / "acting.lock"


def test_a_live_run_refuses_while_another_agent_acts():
    brain, _, backend, _ = make('click 10 10\ndone "x"\n', dry_run=False, app_response_timeout_s=0.01)
    with acting.acting():
        with pytest.raises(AgentActing):
            asyncio.run(brain.run("click it"))
    assert backend.posted == []


def test_a_live_run_holds_the_lock_while_it_acts():
    seen = []
    brain, _, _, _ = make('click 10 10\ndone "x"\n', dry_run=False, app_response_timeout_s=0.01)
    execute = brain.executor.execute

    async def check_then_execute(cmd, frame):
        try:
            with acting.acting():
                seen.append("free")
        except AgentActing:
            seen.append("held")
        return await execute(cmd, frame)

    brain.executor.execute = check_then_execute
    asyncio.run(brain.run("click it"))
    assert seen and set(seen) == {"held"}, seen
    with acting.acting():
        pass  # let go once the run ended


@pytest.mark.parametrize("cfg", [{"dry_run": True}, {"dry_run": False, "guide": True}])
def test_dry_run_and_guide_do_not_take_it(cfg):
    brain, _, _, _ = make('done "x"\n', app_response_timeout_s=0.01, **cfg)
    with acting.acting():
        asyncio.run(brain.run("look"))


def test_an_unwritable_home_refuses_with_a_plain_message(tmp_path, monkeypatch, capsys):
    blocked = tmp_path / "not-a-folder"
    blocked.write_text("a file where the lock folder would go")
    monkeypatch.setattr(acting, "lock_path", lambda: blocked / acting.FILE_NAME)
    with pytest.raises(acting.LockUnavailable, match="cannot create its acting lock"):
        with acting.acting():
            pass

    async def refused(args, cfg):
        with acting.acting():
            pass

    monkeypatch.setattr(cli, "_run_async", refused)
    args = cli.build_parser().parse_args(["run", "--text", "x", "--provider", "fake:s"])
    assert cli.cmd_run(args) == 2
    err = capsys.readouterr().err
    assert "home folder is writable" in err and "Traceback" not in err


def test_insert_says_another_agent_is_acting():
    from test_server import client, send, until

    async def run():
        async with client("background") as (ws, s):
            with acting.acting():
                await send(ws, "answer.insert", text="hello")
                assert "acting on this computer" in (await until(ws, "error", code="agent_acting"))["message"]
                # The app still gets the insert error that closes its "Inserting" note.
                await until(ws, "error", code="insert")
                assert await asyncio.wait_for(s.job, 3) == []
                assert not s.acted

    asyncio.run(run())


def test_a_routine_replay_takes_it_before_it_dispatches():
    # A saved routine's replay dispatches lines itself, outside Brain.run.
    from types import SimpleNamespace

    from voxis.server import routines

    dispatched = []

    async def dispatch(*a):
        dispatched.append(a)

    brain = SimpleNamespace(acting=acting.acting, _dispatch=dispatch)
    with acting.acting():
        with pytest.raises(AgentActing):
            asyncio.run(routines.replay(brain, SimpleNamespace(request="x", steps=[])))
    assert dispatched == []


def test_the_cli_says_why_it_refused(monkeypatch, capsys):
    async def refused(args, cfg):
        raise AgentActing()

    monkeypatch.setattr(cli, "_run_async", refused)
    args = cli.build_parser().parse_args(["run", "--text", "x", "--provider", "fake:s"])
    assert cli.cmd_run(args) == 2
    assert "Another Voxis agent is acting" in capsys.readouterr().err
