"""Tests for shared persistent memory, continuous context, local media commands, and Live memory tool."""

from __future__ import annotations

import asyncio
from pathlib import Path
from types import SimpleNamespace

from voxis import instant, memory
from voxis.live.agent import LiveAgent, build_live_prompt
from voxis.live.resolve import Resolver


def test_memory_store_persists_across_instances_and_redacts_secrets(tmp_path: Path):
    p = tmp_path / "memory.json"
    s1 = memory.MemoryStore(p)
    assert s1.remember("call me Ismail") == "call me Ismail"
    assert s1.add_note("Voxis repo is AM-iSMAIL/Voxis") == "Voxis repo is AM-iSMAIL/Voxis"
    assert s1.add_todo("Build signed MSI installer") == "Build signed MSI installer"
    assert s1.record_task("Remember that I prefer Brave browser") is not None
    # Secrets must be rejected cleanly
    assert s1.remember("my api key is sk-proj-AbCdEf1234567890") is None
    assert s1.add_note("password hunter2") is None

    # Fresh instance simulates a brand-new process/session
    s2 = memory.MemoryStore(p)
    ctx = s2.format_context()
    assert "call me Ismail" in ctx
    assert "I prefer Brave browser" in ctx
    assert "Voxis repo is AM-iSMAIL/Voxis" in ctx
    assert "Build signed MSI installer" in ctx
    assert "hunter2" not in ctx
    assert "sk-proj-" not in ctx

    assert s2.complete_todo("signed MSI") == "Build signed MSI installer"
    assert "Build signed MSI installer" not in s2.format_context()
    assert s2.forget("AM-iSMAIL") == 1
    assert "AM-iSMAIL" not in s2.format_context()


def test_instant_media_commands_match_locally():
    assert instant.match("mute").keys == ("mute",)
    assert instant.match("unmute").keys == ("mute",)
    assert instant.match("volume up").keys == ("volumeup",)
    assert instant.match("volume down").keys == ("volumedown",)
    assert instant.match("pause the video").keys == ("playpause",)
    assert instant.match("resume music").keys == ("playpause",)
    assert instant.match("next track").keys == ("nexttrack",)
    assert instant.match("previous song").keys == ("prevtrack",)
    assert instant.match("type pause") is not None and instant.match("type pause").kind == "type"


def test_live_prompt_includes_memory_tone_and_proactive_rules():
    p = build_live_prompt("windows", memory_context="User preferences: call me Ismail")
    assert "User preferences: call me Ismail" in p
    assert "memory(op, text, limit)" in p
    assert "Tone & empathy:" in p
    assert "media=" in p
    assert "press playpause" in p


def test_live_agent_memory_tool_and_context_update(tmp_path: Path):
    sent: list[str] = []

    class FakeBackend:
        name = "fake"
        model = "fake"
        max_fps = 1.0
        prefers_crops = False

        async def connect(self, prompt, tools):
            return None

        async def send_text(self, text: str):
            sent.append(text)

        async def send_tool_result(self, call_id, name, result):
            return None

        async def close(self):
            return None

    class FakeClock:
        def __init__(self):
            self.t = 10.0

        def now(self):
            return self.t

    session = SimpleNamespace(
        platform="windows",
        clock=FakeClock(),
        state={"frontmost_app": "Brave", "media": "playing: Demo"},
        memory="",
        ring=SimpleNamespace(newest=lambda: None, seq=0),
    )
    agent = LiveAgent(session, FakeBackend(), Resolver(None, None, lambda: None), None)
    agent.memory = memory.MemoryStore(tmp_path / "memory.json")

    async def run():
        assert (await agent.tool_memory("remember", "prefer dark mode"))["ok"] is True
        assert (await agent.tool_memory("note", "website is voxis-bay.vercel.app"))["ok"] is True
        assert (await agent.tool_memory("todo_add", "test toggles"))["ok"] is True
        rec = await agent.tool_memory("recall")
        assert "prefer dark mode" in rec["preferences"]
        assert "website is voxis-bay.vercel.app" in rec["notes"]
        assert "test toggles" in rec["open_todos"]
        assert (await agent.tool_memory("todo_done", "toggles"))["ok"] is True
        await agent._maybe_send_context_update()
        await agent._maybe_send_context_update()  # deduped: same app+media

    asyncio.run(run())
    assert len(sent) == 1
    assert "app=Brave" in sent[0]
    assert "media=playing: Demo" in sent[0]


def test_full_conversation_history_persists_across_sessions_without_truncation(tmp_path: Path):
    mem_path = tmp_path / "memory.json"
    s1 = memory.MemoryStore(mem_path)
    long_msg = "Explain NAVA Q3 numbers in detail. " + ("analysis-block " * 60)  # >900 chars (well past 240)
    assert s1.record_turn("user", long_msg, session_id="sess-1", at="2026-12-28T10:00:00Z") is not None
    assert (
        s1.record_turn("agent", "Full NAVA reply " + ("data " * 80), session_id="sess-1", at="2026-12-28T10:00:05Z")
        is not None
    )
    # Secret redaction masks credentials without dropping the rest of the message or ordinary tech words.
    s1.record_turn(
        "user",
        "My api key is nvapi-secretKey123456789 and password hunter2, also what is the token limit?",
        session_id="sess-1",
        at="2026-12-28T10:01:00Z",
    )
    # Write 40 turns in session 2 (exceeds legacy MAX_TASKS=32 cap).
    for i in range(40):
        s1.record_turn(
            "user", f"session two turn {i} discussing Reliance", session_id="sess-2", at=f"2026-12-29T01:{i:02d}:00Z"
        )

    # Fresh instance simulates process restart / new session.
    s2 = memory.MemoryStore(mem_path)
    assert s2.conversation_count() == 43
    all_turns = s2.load_history()
    assert len(all_turns) == 43
    assert all_turns[0]["text"] == long_msg.strip()
    assert len(all_turns[0]["text"]) > 800
    assert len(all_turns[1]["text"]) > 400
    assert "nvapi-" not in all_turns[2]["text"]
    assert "hunter2" not in all_turns[2]["text"]
    assert "[REDACTED]" in all_turns[2]["text"]
    assert "token limit?" in all_turns[2]["text"]

    # Session filter + pagination + cross-session search + session summaries.
    s1_turns = s2.load_history(session_id="sess-1")
    assert len(s1_turns) == 3
    page = s2.load_history(session_id="sess-2", limit=5, offset=5)
    assert [e["text"] for e in page] == [f"session two turn {i} discussing Reliance" for i in range(30, 35)]
    hits = s2.search_history("nava reply", limit=5)
    assert len(hits) == 1 and hits[0]["session"] == "sess-1"
    sessions = s2.list_sessions()
    assert [x["session"] for x in sessions] == ["sess-2", "sess-1"]
    assert sessions[1]["turns"] == 3

    # Prompt context stays strictly bounded even with long multi-session history.
    ctx = s2.format_context(max_chars=1200)
    assert len(ctx) <= 1200
    assert "session two turn 39" in ctx

    # forget() also removes matching conversation turns.
    removed = s2.forget("NAVA")
    assert removed == 2
    assert s2.search_history("NAVA") == []
    assert s2.conversation_count() == 41


def test_live_agent_records_full_user_and_agent_turns_and_exposes_history_tools(tmp_path: Path):
    from voxis.live.base import LiveEvent

    class FakeBackend:
        name = "fake"
        model = "fake"
        max_fps = 1.0
        prefers_crops = False

    class FakeClock:
        def __init__(self):
            self.t = 1.0

        def now(self):
            return self.t

    emitted: list[tuple[str, dict]] = []

    async def fake_emit(kind, **data):
        emitted.append((kind, data))

    session = SimpleNamespace(
        id="live-sess-42",
        platform="windows",
        clock=FakeClock(),
        state={},
        memory="",
        emit=fake_emit,
        ring=SimpleNamespace(newest=lambda: None, seq=0),
    )
    agent = LiveAgent(session, FakeBackend(), Resolver(None, None, lambda: None), None)
    agent.memory = memory.MemoryStore(tmp_path / "memory.json")

    long_user = "Compare Tata Motors and Maruti " + ("metrics " * 180)  # >1400 chars
    long_agent = "Here is the full comparison: " + ("detail " * 90)  # >600 chars

    async def run():
        await agent._on_event(LiveEvent("transcript_in", text=long_user, final=True))
        await agent._on_event(LiveEvent("transcript_out", text=long_agent))
        await agent._on_event(LiveEvent("turn_complete"))
        await asyncio.gather(*list(agent.tasks))
        hist = await agent.tool_memory("history", limit=10)
        found = await agent.tool_memory("search_history", "Tata Motors")
        sess = await agent.tool_memory("sessions")
        rec = await agent.tool_memory("recall")
        return hist, found, sess, rec

    hist, found, sess, rec = asyncio.run(run())
    assert hist["ok"] is True and hist["total_turns"] == 2
    assert hist["session"] == "all"
    assert hist["turns"][0]["role"] == "user"
    assert hist["turns"][0]["text"] == long_user.strip()
    assert hist["turns"][0]["session"] == "live-sess-42"
    assert hist["turns"][1]["role"] == "agent"
    assert hist["turns"][1]["text"] == long_agent.strip()
    assert found["count"] == 1 and found["matches"][0]["role"] == "user"
    assert sess["count"] == 1 and sess["sessions"][0]["session"] == "live-sess-42"
    assert rec["conversation_turns"] == 2
    assert len(rec["recent_conversation"]) == 2
