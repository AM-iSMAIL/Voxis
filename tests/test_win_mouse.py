"""Unit tests for Windows mouse settings and extra-button macro bindings."""

from __future__ import annotations

import asyncio
from types import SimpleNamespace

from voxis import win_mouse
from voxis.clock import SessionClock
from voxis.live.agent import LiveAgent


def test_macro_crud_button_uniqueness_and_edge_detection(tmp_path, monkeypatch):
    p = tmp_path / "macros.json"
    monkeypatch.setattr(win_mouse, "default_macros_path", lambda: p)

    assert win_mouse.normalize_button("Mouse 5") == "xbutton2"
    assert win_mouse.normalize_button("back") == "xbutton1"
    assert win_mouse.normalize_button("invalid") is None

    r1 = win_mouse.save_macro("trading", ['open "Groww in OS neo"'], "mouse5")
    assert r1["ok"] is True and r1["macro"]["button"] == "xbutton2"
    r2 = win_mouse.save_macro("bad btn", ["press enter"], "powerbtn")
    assert r2["ok"] is False
    r_bad_cmd = win_mouse.save_macro("bad cmd", ["rm -rf /"], "mouse4")
    assert r_bad_cmd["ok"] is False

    # Binding another macro to the same button replaces the old button binding cleanly.
    r3 = win_mouse.save_macro("chart", ['open "TradingView in OS neo"'], "forward")
    assert r3["ok"] is True
    assert win_mouse.button_bindings() == {"xbutton2": ['open "TradingView in OS neo"']}

    assert win_mouse.poll_button_edges(set(), {"xbutton2"}) == ["xbutton2"]
    assert win_mouse.poll_button_edges({"xbutton2"}, {"xbutton2"}) == []

    # Delete by button alias
    d = win_mouse.delete_macro("mouse5")
    assert d["ok"] is True and d["removed"] == 1
    assert win_mouse.list_macros() == []


def test_live_mouse_macro_tool_runs_and_lists(tmp_path, monkeypatch):
    p = tmp_path / "macros.json"
    monkeypatch.setattr(win_mouse, "default_macros_path", lambda: p)
    ran: list[list[str]] = []

    agent = LiveAgent(SimpleNamespace(clock=SessionClock()), SimpleNamespace(), None, None)

    async def fake_act(lines):
        ran.append(list(lines))
        return {"ok": True, "done": ["ok"]}

    monkeypatch.setattr(agent, "tool_act", fake_act)

    async def run():
        b = await agent.tool_mouse_macro(
            op="bind_macro", name="grow", button="mouse4", lines=['open "Groww in OS neo"']
        )
        assert b["ok"] is True
        ls = await agent.tool_mouse_macro(op="list_macros")
        assert ls["ok"] is True and ls["macros"][0]["name"] == "grow"
        rm = await agent.tool_mouse_macro(op="run_macro", name="grow")
        assert rm["ok"] is True and ran == [['open "Groww in OS neo"']]
        miss = await agent.tool_mouse_macro(op="run_macro", name="nope")
        assert miss["ok"] is False

    asyncio.run(run())
