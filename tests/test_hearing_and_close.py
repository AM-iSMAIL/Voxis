"""Tests for enhanced hearing (anti-aliased resample, transcript deltas, VAD) and targeted app closing."""

from __future__ import annotations

import array
import asyncio
import math
from types import SimpleNamespace
from unittest.mock import AsyncMock

import pytest

from voxis import memory as mem_mod
from voxis import win_close
from voxis.clock import SessionClock
from voxis.live.agent import LiveAgent, build_live_prompt
from voxis.live.base import LiveEvent, resample_pcm16
from voxis.live.gemini import GeminiLiveBackend
from voxis.win_close import TopWindow


@pytest.fixture(autouse=True)
def _isolate_memory(tmp_path, monkeypatch):
    monkeypatch.setattr(mem_mod, "default_memory_path", lambda: tmp_path / "memory.json")


def test_extract_close_target_filters_tabs_windows_and_compounds():
    assert win_close.extract_close_target("close Spotify") == "spotify"
    assert win_close.extract_close_target("Please quit Brave browser now.") == "brave"
    assert win_close.extract_close_target("exit Notepad") == "notepad"
    assert win_close.extract_close_target("close my Discord app") == "discord"
    assert win_close.extract_close_target("close the application") == "__active__"
    assert win_close.extract_close_target("close this app") == "__active__"
    assert win_close.extract_close_target("close everything") == "__all__"
    assert win_close.extract_close_target("close all apps") == "__all__"
    assert win_close.extract_close_target("close tab") is None
    assert win_close.extract_close_target("close this tab") is None
    assert win_close.extract_close_target("close this window") is None
    assert win_close.extract_close_target("close Spotify and open Chrome") is None
    assert win_close.extract_close_target("close Voxis") is None
    assert win_close.extract_close_target("shut down the computer") is None


def test_close_app_matches_exe_stem_never_editor_title_or_blocked_processes():
    windows = [
        TopWindow(101, 1000, "Antigravity", "Chrome_WidgetWin_1", "spotify_fix.py - Antigravity"),
        TopWindow(102, 2000, "Spotify", "Chrome_WidgetWin_0", "Spotify Free"),
        TopWindow(103, 3000, "voxis-app", "VoxisWindow", "Voxis"),
        TopWindow(104, 4000, "explorer", "Progman", "Program Manager"),
        TopWindow(105, 4000, "explorer", "CabinetWClass", "Downloads"),
    ]
    posted: list[int] = []
    res = win_close.close_app_windows(
        "Spotify", enumerator=lambda: windows, poster=lambda h: (posted.append(h), True)[1]
    )
    assert res["ok"] is True and res["count"] == 1
    assert posted == [102]  # Antigravity with "spotify_fix.py" in title is NEVER touched.

    # Protected OS/self executables are refused.
    assert win_close.close_app_windows("voxis-app", enumerator=lambda: windows, poster=lambda h: True)["ok"] is False

    # Closing File Explorer closes only folder windows, never the desktop (Progman).
    posted.clear()
    res_exp = win_close.close_app_windows(
        "File Explorer", enumerator=lambda: windows, poster=lambda h: (posted.append(h), True)[1]
    )
    assert res_exp["ok"] is True and posted == [105]


def test_resample_pcm16_applies_antialiasing_lowpass_when_downsampling():
    rate_in = 24_000
    freq_hi = 10_000  # above 8 kHz Nyquist of 16 kHz output
    samples = array.array("h", (int(12000 * math.sin(2 * math.pi * freq_hi * i / rate_in)) for i in range(2400)))
    raw = samples.tobytes()
    out = resample_pcm16(raw, 24_000, 16_000)
    out_arr = array.array("h")
    out_arr.frombytes(out)
    assert abs(len(out_arr) - 1600) <= 1
    rms_in = math.sqrt(sum(s * s for s in samples) / len(samples))
    rms_out = math.sqrt(sum(s * s for s in out_arr) / len(out_arr))
    # Anti-aliasing filter measurably attenuates above-Nyquist energy.
    assert rms_out < rms_in * 0.35


def test_gemini_emits_empty_finished_input_transcription():
    class Stub:
        def __init__(self, msgs):
            self.msgs = list(msgs)

        async def recv_message(self):
            if not self.msgs:
                from voxis.providers.base import ProviderError

                raise ProviderError("closed")
            return self.msgs.pop(0)

    b = GeminiLiveBackend(api_key="k")
    b.session = Stub(
        [
            {"serverContent": {"inputTranscription": {"text": "close "}}},
            {"serverContent": {"inputTranscription": {"text": "Spotify"}}},
            {"serverContent": {"inputTranscription": {"finished": True}}},
        ]
    )

    async def run():
        return [e async for e in b.events()]

    evs = asyncio.run(run())
    tx = [e for e in evs if e.kind == "transcript_in"]
    assert [(e.text, e.final) for e in tx] == [("close ", False), ("Spotify", False), ("", True)]


def test_live_prompt_and_alt_f4_guard_redirect_instead_of_closing_wrong_app(monkeypatch):
    prompt = build_live_prompt("windows")
    assert "close_app(app" in prompt
    assert "never blind `alt+f4`" in prompt

    closed_targets: list[str] = []

    def fake_close(name: str) -> dict:
        closed_targets.append(name)
        return {"ok": True, "app": name, "count": 1, "closed": ["Spotify Free"]}

    monkeypatch.setattr(win_close, "close_app_windows", fake_close)

    sent_lines: list[list[str]] = []

    class FakeSession:
        clock = SessionClock()
        confirmations = False
        platform = "windows"
        state = {"frontmost_app": "Antigravity"}
        ring = SimpleNamespace(seq=1, newest=lambda: None, wait_for=AsyncMock(return_value=None))

        def live_turn(self):
            class _Ctx:
                def __enter__(self):
                    return True

                def __exit__(self, *a):
                    return False

            return _Ctx()

        async def live_act(self, lines):
            sent_lines.append(list(lines))
            return [f"{l} (ok)" for l in lines]

        async def emit(self, *a, **kw):
            pass

    backend = SimpleNamespace(send_text=AsyncMock(), max_fps=1.0, prefers_crops=False, full_duplex=False)
    agent = LiveAgent(FakeSession(), backend, None, None)

    async def run():
        # Streaming delta chunks + empty finished=True preserves full utterance and fires instant close ONCE.
        await agent._on_event(LiveEvent("transcript_in", text="close ", final=False))
        await agent._on_event(LiveEvent("transcript_in", text="Spotify", final=False))
        await agent._on_event(LiveEvent("transcript_in", text="", final=True))
        await agent._on_event(LiveEvent("activity", active=False))
        await asyncio.gather(*list(agent.tasks), return_exceptions=True)
        assert agent.user_text == "close Spotify"
        assert closed_targets == ["spotify"]

        # Full-sentence final replacement does not double text.
        await agent._on_event(LiveEvent("activity", active=True))
        await agent._on_event(LiveEvent("transcript_in", text="close ", final=False))
        await agent._on_event(LiveEvent("transcript_in", text="close Spotify", final=True))
        await asyncio.gather(*list(agent.tasks), return_exceptions=True)
        assert agent.user_text == "close Spotify"
        assert len(closed_targets) == 2

        # Even if model hallucinates press alt+f4 while Antigravity is focused, it NEVER reaches live_act.
        await agent._on_event(LiveEvent("activity", active=True))
        agent.user_text = "close Spotify"
        res = await agent.tool_act(["press alt+f4"])
        assert res["ok"] is True
        assert sent_lines == []
        assert closed_targets[-1] == "spotify"

        # Confirmations=True is respected by tool_close_app.
        agent.s.confirmations = True
        denied = await agent.tool_close_app("Spotify")
        assert denied["ok"] is False and "confirmations are enabled" in denied["error"]

    asyncio.run(run())


def test_win_volume_parses_and_applies_system_and_spotify_max_unmute():
    from voxis import win_volume

    assert win_volume.extract_volume_command("put volume to maximum") == win_volume.VolumeCommand("max", 100, None)
    assert win_volume.extract_volume_command("maximize the volume in Spotify please") == win_volume.VolumeCommand(
        "max", 100, "spotify"
    )
    assert win_volume.extract_volume_command("set volume to 60%") == win_volume.VolumeCommand("set", 60, None)
    assert win_volume.extract_volume_command("unmute") == win_volume.VolumeCommand("unmute", None, None)
    assert win_volume.extract_volume_command("volume down") == win_volume.VolumeCommand("down", None, None)
    assert win_volume.extract_volume_command("open Spotify and max volume") is None

    taps: list[tuple[int, int, bool, bool]] = []

    def fake_tap(vk, count=1, *, ctrl=False, shift=False):
        taps.append((vk, count, ctrl, shift))

    res = win_volume.apply_volume(
        "max",
        app="spotify",
        frontmost_app="Spotify",
        tap_fn=fake_tap,
        focus_spotify_fn=lambda: True,
    )
    assert res["ok"] is True and res["system_applied"] is True and res["spotify_applied"] is True
    assert (win_volume.VK_VOLUME_UP, 50, False, False) in taps
    assert (win_volume.VK_UP, 20, True, False) in taps

    # Unmute uses Up+Down (never blind mute toggle) on Windows and Ctrl+Up on Spotify.
    taps.clear()
    res_u = win_volume.apply_volume(
        "unmute",
        frontmost_app="Spotify",
        tap_fn=fake_tap,
        focus_spotify_fn=lambda: True,
    )
    assert res_u["ok"] is True
    assert taps == [
        (win_volume.VK_VOLUME_UP, 1, False, False),
        (win_volume.VK_VOLUME_DOWN, 1, False, False),
        (win_volume.VK_UP, 1, True, False),
    ]


def test_grounder_fast_timeout_and_voice_first_prompt():
    from voxis.live import resolve

    assert resolve.GROUNDER_ATTEMPT_TIMEOUT_S <= 4.0
    assert resolve.AX_POLL_S <= 0.15
    prompt = build_live_prompt("windows")
    assert "set_volume(" in prompt
    assert "ctrl+k" in prompt
    assert "NOT via `say()`" in prompt


def test_deduplicates_repeated_confirmation_turns_and_instant_notes(monkeypatch):
    from voxis import win_volume

    class Stub:
        def __init__(self, msgs):
            self.msgs = list(msgs)

        async def recv_message(self):
            if not self.msgs:
                from voxis.providers.base import ProviderError

                raise ProviderError("closed")
            return self.msgs.pop(0)

    # Same message carrying both modelTurn.text and outputTranscription yields only ONE transcript_out.
    b = GeminiLiveBackend(api_key="k")
    b.session = Stub(
        [
            {
                "serverContent": {
                    "modelTurn": {"parts": [{"text": "Done, volume maxed."}]},
                    "outputTranscription": {"text": "Done, volume maxed."},
                    "turnComplete": True,
                }
            }
        ]
    )

    async def run_gemini():
        return [e async for e in b.events() if e.kind == "transcript_out"]

    tx_out = asyncio.run(run_gemini())
    assert len(tx_out) == 1

    emitted: list[dict] = []
    sent_text: list[str] = []
    vol_calls: list[str] = []
    monkeypatch.setattr(
        win_volume,
        "apply_volume",
        lambda action, percent=None, app=None, **kw: (
            vol_calls.append(action),
            {"ok": True, "action": action, "spotify_applied": False},
        )[1],
    )

    class FakeSession:
        clock = SessionClock()
        confirmations = False
        platform = "windows"
        state = {"frontmost_app": "Spotify"}
        ring = SimpleNamespace(seq=1, newest=lambda: None, wait_for=AsyncMock(return_value=None))

        async def emit(self, name, **kw):
            if name == "live.transcript" and kw.get("role") == "agent" and kw.get("final"):
                emitted.append(kw)

    async def fake_send_text(t):
        sent_text.append(t)

    backend = SimpleNamespace(send_text=fake_send_text, max_fps=1.0, prefers_crops=False, full_duplex=False)
    agent = LiveAgent(FakeSession(), backend, None, None)

    async def run_agent():
        # Successful instant volume stays silent on send_text (no extra Gemini reply turn).
        await agent._on_event(LiveEvent("transcript_in", text="max volume", final=True))
        await asyncio.gather(*list(agent.tasks), return_exceptions=True)
        assert vol_calls == ["max"]
        assert sent_text == []

        # Duplicate tool_set_volume in the same turn is deduplicated.
        dup = await agent.tool_set_volume(action="max")
        assert dup["ok"] is True and dup.get("already_ran") is True
        assert vol_calls == ["max"]

        # Identical confirmation repeated 3x within 6s emits only ONCE.
        for _ in range(3):
            await agent._on_event(LiveEvent("transcript_out", text="Done, volume maxed."))
            await agent._on_event(LiveEvent("turn_complete"))
        assert len(emitted) == 1

    asyncio.run(run_agent())


def test_transcript_in_and_out_never_repeat_cumulative_or_cross_turn_text():
    emitted_user: list[str] = []
    emitted_agent: list[str] = []

    class FakeSession:
        clock = SessionClock()
        confirmations = False
        platform = "windows"
        state = {"frontmost_app": "Settings"}
        ring = SimpleNamespace(seq=1, newest=lambda: None, wait_for=AsyncMock(return_value=None))

        async def emit(self, name, **kw):
            if name == "live.transcript":
                if kw.get("role") == "user":
                    emitted_user.append(kw["text"])
                elif kw.get("role") == "agent":
                    emitted_agent.append(kw["text"])

    backend = SimpleNamespace(send_text=AsyncMock(), max_fps=1.0, prefers_crops=False, full_duplex=False)
    agent = LiveAgent(FakeSession(), backend, None, None)

    async def run():
        # Cumulative partials + repeated tail without ACTIVITY_START must never balloon.
        await agent._on_event(LiveEvent("transcript_in", text="Turn on", final=False))
        await agent._on_event(LiveEvent("transcript_in", text="Turn on Bluetooth", final=False))
        await agent._on_event(LiveEvent("transcript_in", text="Bluetooth", final=False))
        await agent._on_event(LiveEvent("transcript_in", text="Turn on Bluetooth", final=False))
        assert agent.user_text == "Turn on Bluetooth"
        assert len(emitted_user) == 2

        # turn_complete without finished=True or ACTIVITY_START resets the next utterance cleanly.
        await agent._on_event(LiveEvent("transcript_out", text="Opening", final=False))
        await agent._on_event(LiveEvent("transcript_out", text="Opening Settings", final=False))
        await agent._on_event(LiveEvent("turn_complete"))
        assert emitted_agent[-1] == "Opening Settings"

        await agent._on_event(LiveEvent("transcript_in", text="open Notepad", final=False))
        assert agent.user_text == "open Notepad"

    asyncio.run(run())
    prompt = build_live_prompt("windows")
    assert "never save action commands" in prompt
    assert "instead of looping" in prompt


def test_resolver_cools_down_on_503_and_skips_double_retry_with_fallbacks():
    from voxis.live.resolve import ProviderGrounder, Resolver
    from voxis.providers.base import ProviderError
    from voxis.types import Frame

    class BusyProvider:
        def __init__(self):
            self.calls = 0

        async def stream(self, msgs, images=None, max_tokens=0):
            self.calls += 1
            raise ProviderError("HTTP 503 from generativelanguage.googleapis.com: high demand", status=503)
            yield  # pragma: no cover

    busy = BusyProvider()
    g = ProviderGrounder.__new__(ProviderGrounder)
    g.spec = "gemini:gemini-3-flash-preview"
    g._config = object()
    g.provider = busy
    g.name = g.spec
    g.calls = 0
    g.input_tokens = 0
    g.output_tokens = 0
    g._cooldown_until = {}

    import voxis.providers as prov_mod

    orig = prov_mod.get_provider
    prov_mod.get_provider = lambda spec, cfg: busy
    try:
        r = Resolver(None, g, lambda: Frame(b"\xff\xd8\xff\xd9", 100, 100, 0.0))
        assert asyncio.run(r.find("Bluetooth toggle")) is None
        # With 4 fallback candidates and max_attempts=1, total calls == 4 (not 8).
        assert g.calls == 4
        assert r._grounder_cooldown_until > 0
        # Subsequent call immediately short-circuits during cooldown.
        assert asyncio.run(r.find("Bluetooth toggle")) is None
        assert g.calls == 4
    finally:
        prov_mod.get_provider = orig


def test_close_active_all_and_brave_redirect():
    windows = [
        TopWindow(101, 1000, "brave", "Chrome_WidgetWin_1", "Brave"),
        TopWindow(102, 2000, "Spotify", "Chrome_WidgetWin_0", "Spotify"),
        TopWindow(103, 3000, "voxis-app", "VoxisWindow", "Voxis"),
        TopWindow(104, 4000, "explorer", "Progman", "Program Manager"),
        TopWindow(105, 4000, "explorer", "CabinetWClass", "Downloads"),
    ]
    posted: list[int] = []
    res_active = win_close.close_app_windows(
        "active",
        enumerator=lambda: windows,
        poster=lambda h: (posted.append(h), True)[1],
        active_hwnd=102,
    )
    assert res_active["ok"] is True and posted == [102]
    # When Voxis itself (hwnd 103) is focused, "active" must not close a random background app.
    posted.clear()
    res_self = win_close.close_app_windows(
        "active",
        enumerator=lambda: windows,
        poster=lambda h: (posted.append(h), True)[1],
        active_hwnd=103,
    )
    assert res_self["ok"] is False and posted == []

    posted.clear()
    res_all = win_close.close_app_windows(
        "all",
        enumerator=lambda: windows,
        poster=lambda h: (posted.append(h), True)[1],
    )
    assert res_all["ok"] is True and posted == [101, 102, 105]  # Skips Voxis and Progman

    agent = LiveAgent(SimpleNamespace(clock=SessionClock()), SimpleNamespace(), None, None)
    agent.user_text = "open Brave browser"
    assert agent._fix_open_target('open "Brave browser"') == 'open "Brave browser"'
    assert agent._fix_open_target('open "browser.exe"') == 'open "Brave"'
    assert agent._fix_open_target('open "chrome"') == 'open "Brave"'
    agent.user_text = "open Chrome"
    assert agent._fix_open_target('open "chrome"') == 'open "chrome"'
    prompt = build_live_prompt("windows")
    assert "NEVER tell the user to press keys" in prompt


def test_expanded_context_window_and_realtime_verification(monkeypatch):
    from voxis import memory
    from voxis.decide.local import LocalDecider
    from voxis.live.resolve import ProviderGrounder, Resolver
    from voxis.providers.gemini_live import build_setup_message
    from voxis.types import Frame

    # Expanded Gemini Live sliding window + MEDIUM resolution (thinking_level stays None).
    b = GeminiLiveBackend("gemini-4-live", api_key="k")
    setup = build_setup_message("gemini-4-live", b.config)["setup"]
    assert setup["generationConfig"]["mediaResolution"] == "MEDIA_RESOLUTION_MEDIUM"
    assert "thinkingConfig" not in setup["generationConfig"]
    assert setup["contextWindowCompression"] == {
        "slidingWindow": {"targetTokens": "64000"},
        "triggerTokens": "128000",
    }
    assert memory.MAX_CONTEXT_CHARS == 4000
    assert memory.MAX_TASKS == 32

    # Real-time OS state verifier + honest vision verifier replacing LocalDecider's blind 0.5 "yes".
    windows = [
        TopWindow(101, 1000, "brave", "Chrome_WidgetWin_1", "Brave"),
        TopWindow(102, 2000, "voxis-app", "VoxisWindow", "Voxis"),
    ]
    monkeypatch.setattr(win_close, "list_open_windows", lambda limit=25: [windows[0]])

    class VerifierStub:
        name = "gemini:stub"

        async def stream(self, msgs, images=None, max_tokens=0):
            yield "NO, Bluetooth toggle is off"

    g = ProviderGrounder.__new__(ProviderGrounder)
    g.spec = "gemini:stub"
    g._config = None
    g.provider = VerifierStub()
    g.name = g.spec
    g.calls = 0
    g.input_tokens = 0
    g.output_tokens = 0
    g._cooldown_until = {}

    frame = Frame(b"\xff\xd8\xff\xd9", 100, 100, 1.0)
    session = SimpleNamespace(
        clock=SessionClock(),
        state={"frontmost_app": "Brave", "media": "playing: Track"},
        ring=SimpleNamespace(newest=lambda: frame, wait_for=AsyncMock(return_value=frame)),
    )
    agent = LiveAgent(session, SimpleNamespace(), Resolver(None, g, lambda: frame), LocalDecider())
    assert agent._recent_actions.maxlen == 20

    async def run():
        st = await agent.tool_verify_state("Brave")
        assert st["ok"] is True and st["app_open"] is True and st["frontmost_app"] == "Brave"
        assert st["media"] == "playing: Track"
        assert st["open_windows"] == [{"app": "brave", "title": "Brave"}]

        chk = await agent.tool_check("Is Bluetooth turned on?")
        assert chk["ok"] is True and chk["answer"] == "no"
        assert "off" in chk["reason"]

        # Without a grounder under LocalDecider, check honestly reports unknown instead of lying "yes".
        agent_no_v = LiveAgent(session, SimpleNamespace(), Resolver(None, None, lambda: frame), LocalDecider())
        chk_missing = await agent_no_v.tool_check("Is it done?")
        assert chk_missing["ok"] is False and chk_missing["answer"] == "unknown"

    asyncio.run(run())
