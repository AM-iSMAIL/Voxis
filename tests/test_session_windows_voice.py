"""Regression tests for Windows prompt, Gemini STT defaults/fallback, and bare gemini-live."""

from __future__ import annotations

import asyncio
import json

import pytest

from voxis.audio import local_speech
from voxis.audio.stt import GEMINI_DEFAULT_MODEL, GeminiSTT, GeminiTranscription, make_stt
from voxis.brain.prompt import DRAW_SECTION, GUIDE_PROMPT, system_prompt
from voxis.config import Config
from voxis.providers.gemini_live import DEFAULT_MODEL as GEMINI_LIVE_DEFAULT_MODEL
from voxis.safety.egress import keep_unnamed_local
from voxis.server import session as session_mod
from voxis.server.session import Session


VOICED = b"\x00\x10\x00\xf0" * 8000


def test_windows_prompt_distinguishes_qa_from_typing_and_keeps_guide_non_mac():
    win = system_prompt(platform="windows", app_client=True, draw=True)
    assert 'say "..."' in win
    assert 'answer "..."' in win
    assert 'NEVER use type "..."' in win
    assert 'open "Notepad"' in win
    assert 'open "https://..."' in win
    assert "ctrl+w" in win and "ctrl+tab" in win and "ctrl+l" in win
    assert "scroll X Y DX 0" in win and "drag X1 Y1 X2 Y2" in win
    assert "double X Y" in win and 'open "Settings"' in win
    assert "Hi, how can I help you?" in win

    win_no_draw = system_prompt(platform="windows", app_client=True, draw=False)
    assert DRAW_SECTION not in win_no_draw
    assert 'NEVER use type "..."' in win_no_draw

    win_guide = system_prompt(platform="windows", guide=True)
    assert "their computer" in win_guide
    assert "their Mac" not in win_guide
    assert system_prompt(platform="macos", guide=True) == GUIDE_PROMPT


@pytest.mark.parametrize("spec", ["gemini", "gemini:"])
def test_bare_gemini_stt_normalizes_to_gemini_default(spec):
    stt = make_stt(spec, Config())
    assert isinstance(stt, GeminiTranscription)
    assert GeminiSTT is GeminiTranscription
    assert GEMINI_DEFAULT_MODEL == "gemini-3.5-transcribe"
    assert stt.model == "gemini-3.5-transcribe"
    assert stt.name == "gemini:gemini-3.5-transcribe"


def test_gemini_stt_falls_back_from_404_model(monkeypatch):
    calls = []

    class FakeResp:
        def __init__(self, code, data=None):
            self.status_code = code
            self._data = data or {}
            self.content = b"model deprecated"

        def json(self):
            return self._data

    class FakeClient:
        async def post(self, url, **kwargs):
            calls.append(url)
            if "gemini-2.5-flash:" in url:
                return FakeResp(404)
            return FakeResp(200, {"candidates": [{"content": {"parts": [{"text": "open notepad"}]}}]})

    import voxis.audio.stt as stt_mod

    monkeypatch.setenv("GEMINI_API_KEY", "k")
    monkeypatch.setattr(stt_mod, "client", lambda base_url: FakeClient())
    stt = make_stt("gemini:gemini-2.5-flash", Config())
    text = asyncio.run(stt.transcribe(VOICED, 24000))
    assert text == "open notepad"
    assert len(calls) == 2
    assert "gemini-3.5-transcribe:generateContent" in calls[1]


def test_explicit_gemini_stt_model_is_preserved():
    stt = make_stt("gemini:gemini-3.5-flash-lite", Config())
    assert stt.model == "gemini-3.5-flash-lite"
    assert stt.name == "gemini:gemini-3.5-flash-lite"


def test_windows_missing_stt_key_and_local_live_refusal_do_not_say_mac(monkeypatch):
    monkeypatch.delenv("OPENAI_API_KEY", raising=False)
    monkeypatch.delenv("GEMINI_API_KEY", raising=False)
    monkeypatch.delenv("GOOGLE_API_KEY", raising=False)
    monkeypatch.setattr(local_speech, "downloaded", lambda exclude="": None)

    async def run_missing_key():
        s = Session(Config(provider="fake:demo", decider="local", stt="openai:gpt-4o-mini-transcribe"))
        s.platform = "windows"
        events = []

        async def emit(kind, **data):
            events.append((kind, data))

        s.emit = emit
        await s.listen(VOICED)
        await s.close()
        return events, s.last_error

    events, detail = asyncio.run(run_missing_key())
    assert events and events[0][0] == "error"
    assert "on this Mac" not in detail
    assert "on this PC" in detail

    async def run_live_local():
        sent = []

        class WS:
            async def send(self, msg):
                sent.append(json.loads(msg))

        s = Session(Config(stt="whisper-local", live_provider="gemini-live:gemini-4-live"), ws=WS())
        s.platform = "windows"
        with pytest.raises(ValueError, match="this PC"):
            await s.live_start()
        await s.close()
        return sent

    sent = asyncio.run(run_live_local())
    assert "Voice stays on this PC is on" in sent[-1]["data"]["error"]
    assert "this Mac" not in sent[-1]["data"]["error"]


@pytest.mark.parametrize("stt", ["openai:gpt-4o-mini-transcribe", "off"])
def test_gemini_planner_falls_back_to_gemini_stt_on_missing_key_or_speech_off(monkeypatch, stt):
    monkeypatch.delenv("OPENAI_API_KEY", raising=False)
    monkeypatch.setenv("GEMINI_API_KEY", "test-gemini-key")
    monkeypatch.setattr(local_speech, "downloaded", lambda exclude="": None)

    seen_specs = []
    started = []

    class FakeGeminiSTT:
        async def transcribe(self, pcm, rate):
            return "what is on my screen"

    real_make_stt = make_stt

    def patched_make_stt(spec, cfg):
        seen_specs.append(spec)
        if spec == "gemini":
            return FakeGeminiSTT()
        return real_make_stt(spec, cfg)

    monkeypatch.setattr(session_mod, "make_stt", patched_make_stt)

    async def run():
        s = Session(Config(provider="gemini:gemini-2.5-flash", decider="local", stt=stt))
        events = []

        async def emit(kind, **data):
            events.append((kind, data))

        async def start(text, user=False):
            started.append((text, user))

        s.emit = emit
        s.start = start
        await s.listen(VOICED)
        await s.close()
        return events

    events = asyncio.run(run())
    assert events == []
    assert started == [("what is on my screen", True)]
    assert seen_specs == [stt, "gemini"]


def test_only_named_hosted_blocks_gemini_stt_fallback(monkeypatch):
    monkeypatch.delenv("OPENAI_API_KEY", raising=False)
    monkeypatch.setenv("GEMINI_API_KEY", "test-gemini-key")
    monkeypatch.setattr(local_speech, "downloaded", lambda exclude="": None)

    cfg = Config(provider="gemini:gemini-2.5-flash", decider="local")
    cfg.kept_local += keep_unnamed_local(cfg, "this brain sends data only to hosted services you named")
    assert cfg.stt == "off"

    called = []
    real_make_stt = make_stt

    def patched_make_stt(spec, c):
        called.append(spec)
        return real_make_stt(spec, c)

    monkeypatch.setattr(session_mod, "make_stt", patched_make_stt)

    async def run():
        s = Session(cfg)
        events = []

        async def emit(kind, **data):
            events.append((kind, data))

        s.emit = emit
        await s.listen(VOICED)
        await s.close()
        return events

    events = asyncio.run(run())
    assert called == ["off"]
    assert events and events[0][0] == "error"
    assert events[0][1]["speech_fallback"] is True


def test_user_explicit_stt_off_blocks_gemini_stt_fallback(monkeypatch):
    monkeypatch.setenv("GEMINI_API_KEY", "test-gemini-key")
    monkeypatch.setattr(local_speech, "downloaded", lambda exclude="": None)

    cfg = Config(provider="gemini:gemini-2.5-flash", decider="local", stt="off", named=frozenset({"stt"}))
    called = []
    real_make_stt = make_stt

    def patched_make_stt(spec, c):
        called.append(spec)
        return real_make_stt(spec, c)

    monkeypatch.setattr(session_mod, "make_stt", patched_make_stt)

    async def run():
        s = Session(cfg)
        events = []

        async def emit(kind, **data):
            events.append((kind, data))

        s.emit = emit
        await s.listen(VOICED)
        await s.close()
        return events

    events = asyncio.run(run())
    assert called == ["off"]
    assert events and events[0][1]["speech_fallback"] is True


@pytest.mark.parametrize("spec", ["gemini-live", "gemini-live:"])
def test_bare_gemini_live_provider_normalizes_in_session(monkeypatch, spec):
    monkeypatch.setenv("GEMINI_API_KEY", "test-gemini-key")
    s = Session(Config(provider=spec, decider="local"))
    try:
        brain = s.brain()
        assert brain.provider.name == f"gemini-live:{GEMINI_LIVE_DEFAULT_MODEL}"
    finally:
        s.tasks.close()


def test_live_start_normalizes_bare_gemini_live_spec(monkeypatch):
    from voxis import live as live_mod

    seen = []

    class FakeBackend:
        name = "gemini-live:gemini-live-1"
        model = "gemini-live-1"
        max_fps = 1.0
        prefers_crops = False
        full_duplex = False

        async def connect(self, prompt, tools):
            return None

        async def events(self):
            if False:
                yield None

        async def send_audio(self, pcm):
            pass

        async def send_frame(self, *args, **kwargs):
            pass

        async def close(self):
            pass

    def fake_make_backend(spec, cfg, **kw):
        seen.append(spec)
        return FakeBackend()

    monkeypatch.setattr(live_mod, "make_backend", fake_make_backend)

    async def run():
        s = Session(
            Config(stt="openai:gpt-4o-mini-transcribe", decider="local", live_provider="gemini-live:gemini-live-1")
        )
        events = []

        async def emit(kind, **data):
            events.append((kind, data))

        s.emit = emit
        await s.live_start(provider="gemini-live")
        assert s.live is not None
        await s.live_stop()
        await s.close()
        return events

    events = asyncio.run(run())
    assert seen == ["gemini-live:gemini-live-1"]
    assert any(k == "live.state" and d.get("on") is True for k, d in events)


def test_heard_speech_rejects_laptop_fan_noise_and_passes_speech():
    import math
    from voxis.audio.utterance import heard_speech

    def tone_pcm(dbfs: float, ms: int = 300, rate: int = 24000) -> bytes:
        amp = 32768 * 10 ** (dbfs / 20) * math.sqrt(2)
        n = rate * ms // 1000
        return b"".join(
            int(amp * math.sin(2 * math.pi * 200 * i / rate)).to_bytes(2, "little", signed=True) for i in range(n)
        )

    assert not heard_speech(tone_pcm(-48.0), 24000)
    assert not heard_speech(tone_pcm(-45.0), 24000)
    assert heard_speech(tone_pcm(-35.0), 24000)


def test_gemini_stt_filters_noise_echoes_keeps_real_speech_and_uses_minimal_thinking_only_when_supported(monkeypatch):
    import voxis.audio.stt as stt_mod

    payloads = []

    class FakeResp:
        def __init__(self, code, data=None):
            self.status_code = code
            self._data = data or {}
            self.content = b"bad"

        def json(self):
            return self._data

    def run_stt(spec, reply_text, fail_400_with_thinking=False):
        payloads.clear()

        class FakeClient:
            async def post(self, url, json=None, **kwargs):
                payloads.append((url, json))
                if fail_400_with_thinking and "thinkingConfig" in json.get("generationConfig", {}):
                    return FakeResp(400)
                return FakeResp(200, {"candidates": [{"content": {"parts": [{"text": reply_text}]}}]})

        monkeypatch.setenv("GEMINI_API_KEY", "k")
        monkeypatch.setattr(stt_mod, "client", lambda base_url: FakeClient())
        stt = make_stt(spec, Config())
        return asyncio.run(stt.transcribe(VOICED, 24000))

    # Primary transcribe model does not send thinkingConfig.
    assert run_stt("gemini:gemini-3.5-transcribe", "Can you hear me?") == "Can you hear me?"
    assert "thinkingConfig" not in payloads[0][1]["generationConfig"]

    # Noise/meta outputs, prompt echoes, and canned greeting hallucinations become "".
    for junk in (
        '""',
        "empty string",
        "[inaudible]",
        "No clear human speech.",
        "Transcribe only clear human speech verbatim in its spoken language.",
        "Hi, what can I do for you?",
    ):
        assert run_stt("gemini:gemini-3.5-transcribe", junk) == "", junk

    # Fallback flash-lite sends thinkingConfig=minimal and retries without it on HTTP 400.
    assert run_stt("gemini:gemini-3.5-flash-lite", "open settings", fail_400_with_thinking=True) == "open settings"
    assert payloads[0][1]["generationConfig"]["thinkingConfig"] == {"thinkingLevel": "minimal"}
    assert "thinkingConfig" not in payloads[1][1]["generationConfig"]
