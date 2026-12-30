"""Tests for LiveAgent target reference resolution in act() command lines."""

from __future__ import annotations

import asyncio
from io import BytesIO

from PIL import Image

from voxis.config import Config
from voxis.server.session import Session
from voxis.types import Frame

FIXTURE = [
    dict(role="AXTextField", placeholder="Search", id="search-field", x=907, y=558, w=259, h=20),
    dict(role="AXButton", label="Search", id="search-button", x=1172, y=558, w=57, h=20),
    dict(role="AXButton", title="Jev result 1", id="result-1", x=907, y=612, w=90, h=16),
]


def _jpeg(w: int = 1280, h: int = 831) -> bytes:
    buf = BytesIO()
    Image.new("RGB", (w, h), "black").save(buf, "JPEG")
    return buf.getvalue()


def _session() -> Session:
    cfg = Config(provider="fake:scripted", decider="local", grounder="", live_provider="fake:fixture")
    s = Session(cfg)
    s.capabilities = {"ax.query"}
    s.ring.push(Frame(_jpeg(), 1280, 831, s.clock.now()))

    async def ax_query():
        return FIXTURE

    s.ax_query = ax_query
    return s


def test_text_commands_keep_at_refs_and_emails_verbatim():
    async def run():
        s = _session()
        await s.live_start()
        try:
            a = s.live
            found = await a.tool_find("Search button")
            assert found["ref"] == "t1"

            # Typing a word glued to @t1 (as in an address) or text mentioning @t1 / @"..." must not fail or substitute coordinates.
            for line in (
                'type "alice@t1"',
                'type "bob@t99, hi"',
                'type "ping @t1"',
                "type 'ask @\"Search button\"'",
                'say "Look at @t1"',
            ):
                resolved, err = await a._resolve_line(line)
                assert err is None, (line, err)
                assert resolved == line
        finally:
            await s.live_stop()

    asyncio.run(run())


def test_drag_resolves_both_target_refs():
    async def run():
        s = _session()
        await s.live_start()
        try:
            a = s.live
            # Two inline @"..." descriptions in one drag line.
            resolved, err = await a._resolve_line('drag @"search field" @"Search button"')
            assert err is None, err
            assert resolved == "drag 1036 568 1200 568"

            # Two @tN refs in one drag line.
            resolved_refs, err_refs = await a._resolve_line("drag @t1 @t2")
            assert err_refs is None, err_refs
            assert resolved_refs == "drag 1036 568 1200 568"
        finally:
            await s.live_stop()

    asyncio.run(run())


def test_point_resolves_target_refs():
    # point shows a place (Guide); its @tN and @"..." expand like a click's.
    async def run():
        s = _session()
        await s.live_start()
        try:
            a = s.live
            found = await a.tool_find("Search button")
            resolved, err = await a._resolve_line(f"point @{found['ref']}")
            assert err is None, err
            assert resolved == "point 1200 568"
            resolved, err = await a._resolve_line('point @"search field"')
            assert err is None, err
            assert resolved == "point 1036 568"
            resolved, err = await a._resolve_line('point @t1 "Press here, not @t2"')
            assert err is None, err
            assert resolved == 'point 1200 568 "Press here, not @t2"'
            # A point instruction is text: an @ inside it stays as written.
            resolved, err = await a._resolve_line('point "see @t1"')
            assert err is None, err
            assert resolved == 'point "see @t1"'
        finally:
            await s.live_stop()

    asyncio.run(run())


def test_drag_rejects_ungrounded_destination_coordinates():
    async def run():
        s = _session()
        await s.live_start()
        try:
            a = s.live
            found = await a.tool_find("Search button")
            for bad in (f"drag @{found['ref']} 100 100", "drag 1200 568 100 100"):
                resolved, err = await a._resolve_line(bad)
                assert resolved is None, bad
                assert err is not None and "raw coordinates" in err, (bad, err)
        finally:
            await s.live_stop()

    asyncio.run(run())


def test_windows_live_prompt_includes_open_and_fast_defaults():
    from voxis.config import Config
    from voxis.live.agent import build_live_prompt

    prompt = build_live_prompt("windows")
    assert 'open "App or URL"' in prompt
    assert "ctrl+l" in prompt
    cfg = Config()
    assert cfg.grounder == "gemini:gemini-3-flash-preview"
    assert cfg.live_silence_ms == 300
    assert cfg.app_response_timeout_s == 0.55


def test_resolver_default_wait_falls_through_before_old_1500ms_spin():
    import time
    from voxis.live.resolve import Resolver

    calls = 0

    async def empty_ax():
        nonlocal calls
        calls += 1
        return []

    async def run():
        r = Resolver(empty_ax, None, lambda: None)
        t0 = time.monotonic()
        res = await r.find("Nonexistent button")
        elapsed = time.monotonic() - t0
        assert res is None
        assert elapsed < 0.7, f"expected fast fall-through, got {elapsed:.2f}s across {calls} polls"

    asyncio.run(run())


def test_live_audio_suppresses_echo_and_uses_high_start_sensitivity_with_preroll():
    from types import SimpleNamespace
    from voxis.clock import SessionClock
    from voxis.live.agent import LiveAgent
    from voxis.live.gemini import GeminiLiveBackend
    from voxis.providers.gemini_live import build_setup_message

    b = GeminiLiveBackend("gemini-4-live", api_key="k", silence_ms=300)
    setup = build_setup_message("gemini-4-live", b.config)
    aad = setup["setup"]["realtimeInputConfig"]["automaticActivityDetection"]
    assert aad["startOfSpeechSensitivity"] == "START_SENSITIVITY_HIGH"
    assert aad["prefixPaddingMs"] == 280
    assert aad["silenceDurationMs"] == 300

    sent: list[bytes] = []

    class FakeBackend:
        max_fps = 1.0
        prefers_crops = False
        duplex = False

        async def send_audio(self, pcm: bytes, rate: int) -> None:
            sent.append(pcm)

    s = SimpleNamespace(clock=SessionClock())
    agent = LiveAgent(s, FakeBackend(), None, None, speak=True)
    agent.playing_until = s.clock.now() + 2.0

    async def run():
        loud = b"\x00\x30" * 480
        task = asyncio.create_task(agent._audio())
        agent.feed_audio(loud)
        agent.audio_q.put_nowait(None)
        await task
        assert len(sent) == 1 and sent[0] == bytes(len(loud))

    asyncio.run(run())


def test_live_scroll_scales_small_ticks_and_youtube_guidance():
    from voxis.live.agent import build_live_prompt

    prompt = build_live_prompt("windows")
    assert 'scroll @"target" 0 600' in prompt
    assert "youtube.com/results" in prompt

    async def run():
        s = _session()
        await s.live_start()
        try:
            a = s.live
            found = await a.tool_find("Search button")
            resolved, err = await a._resolve_line(f"scroll @{found['ref']} 0 5")
            assert err is None, err
            assert resolved.endswith(" 0 600"), resolved
            resolved_up, err_up = await a._resolve_line(f"scroll @{found['ref']} 0 -4")
            assert err_up is None, err_up
            assert resolved_up.endswith(" 0 -480"), resolved_up
        finally:
            await s.live_stop()

    asyncio.run(run())


def test_context_switch_invalidates_stale_refs_and_awaits_post_open_frame():
    async def run():
        s = _session()
        s.state = {"frontmost_app": "Notepad"}
        await s.live_start()
        try:
            a = s.live
            found = await a.tool_find("Search button")
            # Switching apps invalidates @tN cached from the old window.
            s.state = {"frontmost_app": "Brave"}
            resolved, err = await a._resolve_line(f"click @{found['ref']}")
            assert resolved is None
            assert err is not None and "unknown ref" in err

            # After `open ...`, a subsequent @"target" waits for the new frame instead of using stale state.
            events: list[str] = []

            async def fake_act(lines):
                events.append(lines[0])
                if lines[0].startswith("open "):

                    async def push_new():
                        await asyncio.sleep(0.02)
                        s.ring.push(Frame(_jpeg(), 1280, 831, s.clock.now(), changed=True))

                    asyncio.create_task(push_new())
                return [f"{lines[0]} (ok)"]

            s.live_act = fake_act
            res = await a.tool_act(['open "Brave"', 'click @"Search button"'])
            assert res["ok"] is True, res
            assert events[0] == 'open "Brave"' and events[1].startswith("click ")
        finally:
            await s.live_stop()

    asyncio.run(run())


def test_gemini_400_retry_restores_thinking_headroom():
    from voxis.providers.base import Message, ProviderError
    from voxis.providers.gemini import (
        THINKING_HEADROOM,
        _drop_thinking_for_retry,
        build_payload,
        default_thinking,
    )

    thinking = default_thinking("gemini-3-flash-preview")
    assert thinking == {"thinkingLevel": "minimal"}
    payload = build_payload([Message("user", "click")], [], 512, thinking)
    assert payload["generationConfig"]["maxOutputTokens"] == 512
    assert _drop_thinking_for_retry(payload, ProviderError("HTTP 400 from gemini")) is True
    assert "thinkingConfig" not in payload["generationConfig"]
    assert payload["generationConfig"]["maxOutputTokens"] == 512 + THINKING_HEADROOM


def test_grounder_locate_uses_512_tokens_and_resilient_parsing():
    from voxis.live.resolve import ProviderGrounder

    class Stub:
        def __init__(self, space, reply):
            self.coordinate_space, self.reply = space, reply
            self.max_tokens = None

        async def stream(self, msgs, images=None, max_tokens=0):
            self.max_tokens = max_tokens
            yield self.reply

    def locate(space, reply):
        stub = Stub(space, reply)
        g = ProviderGrounder.__new__(ProviderGrounder)
        g.provider, g.calls, g.input_tokens, g.output_tokens = stub, 0, 0, 0
        pt = asyncio.run(g.locate("first video", Frame(_jpeg(1000, 1000), 1000, 1000, 0.0)))
        return pt, stub.max_tokens

    for reply in (
        "click 260, 254",
        "Click 260 254",
        "`click 260, 254`",
        "```\nClick 260, 254.\n```",
        "click (260, 254)",
    ):
        pt, max_tok = locate("norm1000", reply)
        assert pt == (260, 254), reply
        assert max_tok == 512
    assert locate("pixels", "Click 260, 254")[0] == (260, 254)
    assert locate("norm1000", 'say "not found"')[0] is None
    assert locate("norm1000", 'say "click 260 254"')[0] is None


def test_match_ax_rejects_visual_sidebar_hijack_and_keeps_real_ax():
    from voxis.live.resolve import match_ax

    youtube_ax = [
        {"role": "AXButton", "title": "Upload video", "x": 1100, "y": 40, "w": 40, "h": 40},
        {"role": "AXLink", "title": "Your videos", "x": 20, "y": 320, "w": 160, "h": 30},
    ]
    assert match_ax("first video", youtube_ax) is None
    assert match_ax("first thumbnail", youtube_ax) is None
    assert match_ax("cat video", youtube_ax) is None
    assert match_ax("Your videos", youtube_ax)[0]["title"] == "Your videos"

    video_links = [
        {"role": "AXLink", "title": "Video 1", "x": 240, "y": 120, "w": 300, "h": 180},
        {"role": "AXLink", "title": "Video 2", "x": 580, "y": 120, "w": 300, "h": 180},
    ]
    assert match_ax("first video", video_links)[0]["title"] == "Video 1"
    assert match_ax("second video", video_links)[0]["title"] == "Video 2"
    assert match_ax("Search button", FIXTURE)[0]["id"] == "search-button"


def test_resolver_skips_local_chooser_and_empty_screen_ax_retry_to_grounder():
    import time
    from voxis.decide.local import LocalDecider
    from voxis.live.resolve import Resolver

    class StubGrounder:
        name = "stub"

        def __init__(self):
            self.calls = 0

        async def locate(self, target, frame):
            self.calls += 1
            return (320, 180)

    async def run():
        frame = Frame(_jpeg(), 1280, 831, 0.0)
        # Single unmatched AX node must not be hijacked by LocalDecider before vision grounder runs.
        g1 = StubGrounder()
        r1 = Resolver(
            lambda: asyncio.sleep(
                0, result=[{"role": "AXButton", "title": "Upload video", "x": 10, "y": 10, "w": 80, "h": 24}]
            ),
            g1,
            lambda: frame,
            chooser=LocalDecider(),
        )
        found1 = await r1.find("first video", wait_s=0.05)
        assert found1 is not None and found1.via == "grounder:stub" and (found1.x, found1.y) == (320, 180)
        assert g1.calls == 1

        # Empty AX in Screen mode (elements=None) with grounder skips wait_s sleep and locates right away.
        ax_calls = 0

        async def empty_ax():
            nonlocal ax_calls
            ax_calls += 1
            return []

        g2 = StubGrounder()
        r2 = Resolver(empty_ax, g2, lambda: frame, chooser=LocalDecider())
        t0 = time.monotonic()
        found2 = await r2.find("first thumbnail", wait_s=5.0)
        elapsed = time.monotonic() - t0
        assert found2 is not None and found2.via == "grounder:stub" and (found2.x, found2.y) == (320, 180)
        assert ax_calls == 1 and g2.calls == 1 and elapsed < 0.5

    asyncio.run(run())


def test_live_grounder_key_check_and_provider_fallback(monkeypatch):
    monkeypatch.delenv("GEMINI_API_KEY", raising=False)
    monkeypatch.delenv("GOOGLE_API_KEY", raising=False)
    monkeypatch.delenv("OPENROUTER_API_KEY", raising=False)
    monkeypatch.delenv("OPENAI_API_KEY", raising=False)

    async def run():
        # No Gemini key and no OpenRouter key -> grounder is None cleanly.
        s1 = Session(
            Config(provider="openrouter:anthropic/claude-haiku-5.5", decider="local", live_provider="fake:fixture")
        )
        await s1.live_start()
        try:
            assert s1.live.resolver.grounder is None
        finally:
            await s1.live_stop()

        # No Gemini key, provider is fake -> grounder stays None.
        s2 = Session(Config(provider="fake:scripted", decider="local", live_provider="fake:fixture"))
        await s2.live_start()
        try:
            assert s2.live.resolver.grounder is None
        finally:
            await s2.live_stop()

        # No Gemini key, provider has key and supports images -> falls back to cfg.provider.
        monkeypatch.setenv("OPENAI_API_KEY", "test-openai-key")
        s3 = Session(Config(provider="openai:gpt-4o", decider="local", live_provider="fake:fixture"))
        await s3.live_start()
        try:
            assert s3.live.resolver.grounder is not None
            assert s3.live.resolver.grounder.name == "openai:gpt-4o"
        finally:
            await s3.live_stop()

    asyncio.run(run())


def test_live_grounder_never_leaks_to_unselected_gemini(monkeypatch):
    from voxis.server.session import _live_grounder

    monkeypatch.setenv("GEMINI_API_KEY", "test-gemini-key")
    monkeypatch.setenv("OPENAI_API_KEY", "test-openai-key")

    # Local Ollama session never sends screenshots to Gemini even with GEMINI_API_KEY set.
    ollama_cfg = Config(provider="ollama:qwen3-vl", decider="local", live_provider="fake:fixture")
    assert _live_grounder(ollama_cfg) is None

    # OpenAI session with non-Gemini live does not unexpectedly pick Gemini even when GEMINI_API_KEY is set.
    openai_cfg = Config(provider="openai:gpt-4o", decider="local")
    g_openai = _live_grounder(openai_cfg, live_spec="openai-realtime:gpt-realtime")
    assert g_openai is not None and g_openai.name == "openai:gpt-4o"

    # When only_named_hosted is set and grounder is unnamed, _live_grounder returns None.
    restricted_cfg = Config(provider="openai:gpt-4o", decider="local", only_named_hosted=True)
    assert _live_grounder(restricted_cfg, live_spec="gemini-live:gemini-4-live") is None

    # Explicitly named Gemini grounder still works.
    explicit_cfg = Config(
        provider="gemini:gemini-3-flash-preview",
        decider="local",
        grounder="gemini:gemini-3-flash-preview",
        only_named_hosted=True,
        named=frozenset({"grounder"}),
    )
    g_gemini = _live_grounder(explicit_cfg, live_spec="gemini-live:gemini-4-live")
    assert g_gemini is not None and g_gemini.name == "gemini:gemini-3-flash-preview"
