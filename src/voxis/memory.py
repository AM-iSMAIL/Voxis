"""Shared persistent cross-session memory (`~/.voxis/memory.json`) and full
append-only conversation history (`~/.voxis/conversations.jsonl`).

`memory.json` matches `clients/windows/src/ui/store/memory.rs` so both the
Windows UI and the Python Live/planner brain share the same local file safely:
  - preferences: how the user likes things done
  - notes: facts about what we have / built / decided
  - todos: open and completed items for what we will do next
  - tasks: recent user requests / actions (what we did)

`conversations.jsonl` retains full, untruncated, secret-redacted user/agent
turns across all sessions without slowing down or breaking `memory.json`.
"""

from __future__ import annotations

import json
import os
import re
import tempfile
import threading
import uuid
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

MAX_TASKS = 32
MAX_PREFERENCES = 32
MAX_NOTES = 48
MAX_TODOS = 48
MAX_ENTRY_CHARS = 240
MAX_CONTEXT_CHARS = 4000
MAX_CONVERSATION_CONTEXT_CHARS = 1800
MAX_SEARCH_LIMIT = 100
_MAX_CONV_BYTES = 10 * 1024 * 1024

_CONV_LOCK = threading.Lock()
_SECRET_WORDS = ("password", "passcode", "api key", "api_key", "secret", "token")
_SECRET_PREFIXES = re.compile(r"^(?:nvapi-|AIza|sk-|ghp_|github_pat_|AKIA)", re.I)
_SECRET_ASSIGN_RE = re.compile(
    r"\b(password|passcode|api[_ ]?key|client[_ ]?secret|access[_ ]?token|secret|token)(\s*(?:is|=|:)\s*)(\S+)",
    re.I,
)
_PASS_SPACE_RE = re.compile(r"\b(password|passcode)(\s+)(\S+)", re.I)
_PASS_NON_SECRET = frozenset(
    {"is", "was", "has", "reset", "manager", "field", "prompt", "settings", "policy", "change", "forgot", "or", "and"}
)

_PREF_PREFIXES = ("remember that ", "remember: ", "remember ")
_DIRECT_PREF_PREFIXES = (
    "i prefer ",
    "i always ",
    "i never ",
    "i like ",
    "i use ",
    "call me ",
    "my name is ",
)


def default_memory_path() -> Path:
    return Path.home() / ".voxis" / "memory.json"


def default_conversations_path() -> Path:
    return Path.home() / ".voxis" / "conversations.jsonl"


def new_session_id() -> str:
    return f"{datetime.now(timezone.utc).strftime('%Y%m%dT%H%M%SZ')}-{uuid.uuid4().hex[:6]}"


def _utc_now() -> str:
    return datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def _looks_secret(word: str) -> bool:
    core = word.strip(".,;:!?\"'()[]{}<>")
    if _SECRET_PREFIXES.match(core):
        return True
    if len(core) < 20:
        return False
    allowed = all(c.isalnum() or c in "-_./+=" for c in core)
    return allowed and any(c.isdigit() for c in core) and any(c.isalpha() for c in core)


def redact_conversation_text(text: str) -> str:
    """Redact credentials inside a turn without dropping or truncating the rest."""
    raw = str(text or "").replace("\r\n", "\n").replace("\r", "\n").strip()
    if not raw:
        return ""
    out = _SECRET_ASSIGN_RE.sub(lambda m: f"{m.group(1)}{m.group(2)}[REDACTED]", raw)

    def _mask_pass(m: re.Match[str]) -> str:
        val = m.group(3)
        if val.strip(".,;:!?\"'()[]{}<>").lower() in _PASS_NON_SECRET:
            return m.group(0)
        return f"{m.group(1)}{m.group(2)}[REDACTED]"

    out = _PASS_SPACE_RE.sub(_mask_pass, out)
    # Mask standalone secret-looking tokens while preserving line breaks and spacing.
    out_lines: list[str] = []
    for line in out.split("\n"):
        parts = line.split(" ")
        masked = ["[REDACTED]" if _looks_secret(w) else w for w in parts]
        out_lines.append(" ".join(masked))
    return "\n".join(out_lines).strip()


def clean_entry(text: str) -> str | None:
    """Strip secret-looking tokens and refuse entries naming credentials."""
    raw = str(text or "").strip()
    if not raw:
        return None
    low = raw.lower()
    if any(k in low for k in _SECRET_WORDS):
        return None
    words = [w for w in raw.split() if not _looks_secret(w)]
    joined = " ".join(words).strip()
    if not joined:
        return None
    return joined[:MAX_ENTRY_CHARS]


def extract_preference(text: str) -> str | None:
    t = str(text or "").strip()
    low = t.lower()
    for p in _PREF_PREFIXES:
        if low.startswith(p) and len(t) > len(p):
            return t[len(p) :].strip()
    for p in _DIRECT_PREF_PREFIXES:
        if low.startswith(p):
            return t
    return None


def _empty() -> dict[str, Any]:
    return {"version": 1, "preferences": [], "tasks": [], "notes": [], "todos": []}


def _norm_entries(raw: Any, *, allow_done: bool = False) -> list[dict[str, Any]]:
    if not isinstance(raw, list):
        return []
    out: list[dict[str, Any]] = []
    for item in raw:
        if not isinstance(item, dict):
            continue
        text = item.get("text")
        if not isinstance(text, str) or not text.strip():
            continue
        entry: dict[str, Any] = {"at": str(item.get("at") or ""), "text": text.strip()[:MAX_ENTRY_CHARS]}
        if allow_done:
            entry["done"] = bool(item.get("done", False))
        out.append(entry)
    return out


class MemoryStore:
    def __init__(self, path: Path | None = None, conversations_path: Path | None = None):
        self.path = Path(path) if path is not None else default_memory_path()
        if conversations_path is not None:
            self.conversations_path = Path(conversations_path)
        elif path is not None:
            self.conversations_path = self.path.parent / "conversations.jsonl"
        else:
            self.conversations_path = default_conversations_path()
        self._cache_sig: tuple[int, int] | None = None
        self._cache_data: dict[str, Any] | None = None

    def load(self) -> dict[str, Any]:
        try:
            st = self.path.stat()
            sig = (st.st_mtime_ns, st.st_size)
            if self._cache_sig == sig and self._cache_data is not None:
                return json.loads(json.dumps(self._cache_data))
            data = json.loads(self.path.read_text(encoding="utf-8"))
        except (OSError, ValueError):
            self._cache_sig = None
            self._cache_data = None
            return _empty()
        if not isinstance(data, dict):
            return _empty()
        norm = {
            "version": int(data.get("version") or 1),
            "preferences": _norm_entries(data.get("preferences"))[:MAX_PREFERENCES],
            "tasks": _norm_entries(data.get("tasks"))[:MAX_TASKS],
            "notes": _norm_entries(data.get("notes"))[:MAX_NOTES],
            "todos": _norm_entries(data.get("todos"), allow_done=True)[:MAX_TODOS],
        }
        self._cache_sig = sig
        self._cache_data = norm
        return json.loads(json.dumps(norm))

    def save(self, data: dict[str, Any]) -> None:
        self.path.parent.mkdir(parents=True, exist_ok=True)
        payload = json.dumps(data, indent=2, ensure_ascii=False, sort_keys=True)
        fd, tmp = tempfile.mkstemp(prefix=".memory-", suffix=".tmp", dir=str(self.path.parent))
        try:
            with os.fdopen(fd, "w", encoding="utf-8", newline="\n") as fp:
                fp.write(payload)
            os.replace(tmp, self.path)
            st = self.path.stat()
            self._cache_sig = (st.st_mtime_ns, st.st_size)
            self._cache_data = json.loads(json.dumps(data))
        except Exception:
            try:
                os.unlink(tmp)
            except OSError:
                pass
            raise

    def _upsert(self, bucket: str, text: str, limit: int, *, todo: bool = False) -> str | None:
        clean = clean_entry(text)
        if not clean:
            return None
        data = self.load()
        ts = _utc_now()
        items = [e for e in data[bucket] if e["text"].lower() != clean.lower()]
        entry: dict[str, Any] = {"at": ts, "text": clean}
        if todo:
            entry["done"] = False
        items.insert(0, entry)
        data[bucket] = items[:limit]
        self.save(data)
        return clean

    def remember(self, text: str) -> str | None:
        return self._upsert("preferences", text, MAX_PREFERENCES)

    def add_note(self, text: str) -> str | None:
        return self._upsert("notes", text, MAX_NOTES)

    def record_task(self, text: str) -> str | None:
        clean = self._upsert("tasks", text, MAX_TASKS)
        pref = extract_preference(text)
        if pref:
            self.remember(pref)
        return clean

    def add_todo(self, text: str) -> str | None:
        return self._upsert("todos", text, MAX_TODOS, todo=True)

    def complete_todo(self, query: str) -> str | None:
        q = str(query or "").strip().lower()
        if not q:
            return None
        data = self.load()
        matched: str | None = None
        for item in data["todos"]:
            if not item.get("done") and q in item["text"].lower():
                item["done"] = True
                item["at"] = _utc_now()
                matched = item["text"]
                break
        if matched is not None:
            self.save(data)
        return matched

    def record_turn(
        self,
        role: str,
        text: str,
        *,
        session_id: str = "",
        at: str | None = None,
    ) -> dict[str, Any] | None:
        """Append one full, secret-redacted conversation turn to conversations.jsonl."""
        role_clean = str(role or "").strip().lower()
        if role_clean not in ("user", "agent"):
            return None
        clean = redact_conversation_text(text)
        if not clean:
            return None
        entry = {
            "at": str(at or _utc_now()),
            "session": str(session_id or "default").strip() or "default",
            "role": role_clean,
            "text": clean,
        }
        line = json.dumps(entry, ensure_ascii=False) + "\n"
        with _CONV_LOCK:
            self.conversations_path.parent.mkdir(parents=True, exist_ok=True)
            try:
                if self.conversations_path.exists() and self.conversations_path.stat().st_size >= _MAX_CONV_BYTES:
                    archive = self.conversations_path.with_name(self.conversations_path.stem + ".1.jsonl")
                    os.replace(self.conversations_path, archive)
            except OSError:
                pass
            with self.conversations_path.open("a", encoding="utf-8", newline="\n") as fp:
                fp.write(line)
        return entry

    def _read_all_turns(self) -> list[dict[str, Any]]:
        try:
            raw_lines = self.conversations_path.read_text(encoding="utf-8").splitlines()
        except OSError:
            return []
        out: list[dict[str, Any]] = []
        for raw in raw_lines:
            if not raw.strip():
                continue
            try:
                item = json.loads(raw)
            except ValueError:
                continue
            if not isinstance(item, dict):
                continue
            role = item.get("role")
            text = item.get("text")
            if role not in ("user", "agent") or not isinstance(text, str) or not text.strip():
                continue
            out.append(
                {
                    "at": str(item.get("at") or ""),
                    "session": str(item.get("session") or "default"),
                    "role": role,
                    "text": text,
                }
            )
        return out

    def _slice_turns(
        self,
        turns: list[dict[str, Any]],
        *,
        session_id: str = "",
        limit: int | None = None,
        offset: int = 0,
    ) -> list[dict[str, Any]]:
        sid = str(session_id or "").strip()
        if sid:
            turns = [e for e in turns if e["session"] == sid]
        if limit is None and offset <= 0:
            return turns
        off = max(0, int(offset))
        end = len(turns) - off
        if end <= 0:
            return []
        if limit is None:
            return turns[:end]
        lim = max(1, int(limit))
        return turns[max(0, end - lim) : end]

    def load_history_with_count(
        self,
        *,
        session_id: str = "",
        limit: int | None = None,
        offset: int = 0,
    ) -> tuple[list[dict[str, Any]], int]:
        turns = self._read_all_turns()
        return self._slice_turns(turns, session_id=session_id, limit=limit, offset=offset), len(turns)

    def load_history(
        self,
        *,
        session_id: str = "",
        limit: int | None = None,
        offset: int = 0,
    ) -> list[dict[str, Any]]:
        """Read full or paginated conversation turns (chronological within the returned slice)."""
        return self._slice_turns(self._read_all_turns(), session_id=session_id, limit=limit, offset=offset)

    def conversation_count(self) -> int:
        return len(self._read_all_turns())

    def search_history(self, query: str, *, limit: int = 20) -> list[dict[str, Any]]:
        """Case-insensitive multi-term search across all saved sessions, newest matches first."""
        terms = [t for t in str(query or "").strip().lower().split() if t]
        if not terms:
            return []
        lim = max(1, min(MAX_SEARCH_LIMIT, int(limit)))
        matches: list[dict[str, Any]] = []
        for entry in reversed(self._read_all_turns()):
            low = entry["text"].lower()
            if all(t in low for t in terms):
                matches.append(entry)
                if len(matches) >= lim:
                    break
        return matches

    def list_sessions(self, *, limit: int = 20) -> list[dict[str, Any]]:
        """Summarize saved conversation sessions, newest activity first."""
        lim = max(1, min(MAX_SEARCH_LIMIT, int(limit)))
        by_sid: dict[str, dict[str, Any]] = {}
        order: list[str] = []
        for entry in self._read_all_turns():
            sid = entry["session"]
            if sid not in by_sid:
                by_sid[sid] = {
                    "session": sid,
                    "started_at": entry["at"],
                    "ended_at": entry["at"],
                    "turns": 0,
                    "preview": "",
                }
                order.append(sid)
            info = by_sid[sid]
            info["ended_at"] = entry["at"] or info["ended_at"]
            info["turns"] += 1
            if not info["preview"] and entry["role"] == "user":
                info["preview"] = entry["text"][:100]
        return [by_sid[sid] for sid in reversed(order)][:lim]

    def _forget_conversations(self, q: str) -> int:
        with _CONV_LOCK:
            turns = self._read_all_turns()
            if not turns:
                return 0
            kept = [e for e in turns if q not in e["text"].lower() and q not in e["session"].lower()]
            removed = len(turns) - len(kept)
            if not removed:
                return 0
            self.conversations_path.parent.mkdir(parents=True, exist_ok=True)
            fd, tmp = tempfile.mkstemp(prefix=".conv-", suffix=".tmp", dir=str(self.conversations_path.parent))
            try:
                with os.fdopen(fd, "w", encoding="utf-8", newline="\n") as fp:
                    for e in kept:
                        fp.write(json.dumps(e, ensure_ascii=False) + "\n")
                os.replace(tmp, self.conversations_path)
            except Exception:
                try:
                    os.unlink(tmp)
                except OSError:
                    pass
                raise
            return removed

    def forget(self, query: str) -> int:
        q = str(query or "").strip().lower()
        if not q:
            return 0
        data = self.load()
        removed = 0
        for bucket in ("preferences", "notes", "todos", "tasks"):
            kept = [e for e in data[bucket] if q not in e["text"].lower()]
            removed += len(data[bucket]) - len(kept)
            data[bucket] = kept
        if removed:
            self.save(data)
        removed += self._forget_conversations(q)
        return removed

    def format_conversation_context(
        self,
        *,
        max_chars: int = MAX_CONVERSATION_CONTEXT_CHARS,
        max_turns: int = 20,
    ) -> str:
        """Bounded tail of recent cross-session conversation for prompt injection."""
        if max_chars <= 0:
            return ""
        turns = self.load_history(limit=max_turns)
        if not turns:
            return ""
        header = "Recent conversation across sessions (oldest -> newest; full history searchable via memory):"
        chosen: list[str] = []
        used = len(header)
        for e in reversed(turns):
            ts = e["at"][5:16].replace("T", " ") if len(e["at"]) >= 16 else e["at"]
            snippet = " ".join(e["text"].split())
            if len(snippet) > 280:
                snippet = snippet[:277] + "..."
            line = f"[{ts}] {e['role']}: {snippet}" if ts else f"{e['role']}: {snippet}"
            if used + 1 + len(line) > max_chars:
                if not chosen:
                    avail = max(0, max_chars - len(header) - 1)
                    if avail >= 16:
                        chosen.append(line[:avail])
                break
            chosen.append(line)
            used += 1 + len(line)
        if not chosen:
            return ""
        return "\n".join([header, *reversed(chosen)])[:max_chars]

    def format_context(self, max_chars: int = MAX_CONTEXT_CHARS) -> str:
        data = self.load()
        lines: list[str] = []
        if data["preferences"]:
            lines.append("User preferences: " + " | ".join(e["text"] for e in data["preferences"]))
        if data["notes"]:
            lines.append("Known context: " + " | ".join(e["text"] for e in data["notes"]))
        open_todos = [e["text"] for e in data["todos"] if not e.get("done")]
        if open_todos:
            lines.append("Open todos: " + " | ".join(open_todos))
        if data["tasks"]:
            lines.append("Recent tasks (newest first): " + " | ".join(e["text"] for e in data["tasks"][:20]))
        base = "\n".join(lines)[:max_chars]
        remaining = max_chars - len(base) - (1 if base else 0)
        if remaining >= 120:
            conv = self.format_conversation_context(max_chars=min(remaining, MAX_CONVERSATION_CONTEXT_CHARS))
            if conv:
                return f"{base}\n{conv}" if base else conv
        return base
