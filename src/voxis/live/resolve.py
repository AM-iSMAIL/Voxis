"""Resolve a spoken target ("the search field", "the second result") to a point.

Order, cheapest first:
1. the accessibility tree from the client (zero model cost, a few ms);
2. a grounding model on the newest frame (configurable: Gemini computer use,
   any vision model through a provider spec, or a local MLX/LM Studio server
   through `openai-compatible:` / `lmstudio:`).

The live model never sends raw coordinates it is unsure of: it names the
target and this module finds it.
"""

from __future__ import annotations

import asyncio
import re
import sys
import time
from dataclasses import dataclass
from typing import Any, Awaitable, Callable

from ..capture.ring import FrameRing
from ..commands import POINTER, Command, parse_all, parse_line
from ..elements import ElementStore, ElementTable
from ..providers.base import Message, blip_delay, next_step
from ..types import Frame

TEXT_ROLES = {"AXTextField", "AXTextArea", "AXSearchField", "AXComboBox", "field", "document", "combobox"}
BUTTON_ROLES = {
    "AXButton",
    "AXMenuButton",
    "AXPopUpButton",
    "AXLink",
    "AXCheckBox",
    "AXRadioButton",
    "AXTab",
    "AXMenuItem",
    "button",
    "link",
    "checkbox",
    "radio",
    "tab",
    "menuitem",
}
ROLE_WORDS: dict[str, set[str]] = {
    "field": TEXT_ROLES,
    "box": TEXT_ROLES,
    "input": TEXT_ROLES,
    "textbox": TEXT_ROLES,
    "searchbox": TEXT_ROLES,
    "bar": TEXT_ROLES,
    "button": BUTTON_ROLES,
    "link": {"AXLink", "link"},
    "checkbox": {"AXCheckBox", "checkbox"},
    "tab": {"AXTab", "AXRadioButton", "tab", "radio"},
    "menu": {"AXMenuItem", "AXMenuButton", "AXPopUpButton", "AXMenuBarItem", "menuitem"},
}
ORDINALS = {
    "first": 1,
    "1st": 1,
    "second": 2,
    "2nd": 2,
    "third": 3,
    "3rd": 3,
    "fourth": 4,
    "4th": 4,
    "fifth": 5,
    "5th": 5,
    "sixth": 6,
    "6th": 6,
    "seventh": 7,
    "eighth": 8,
    "ninth": 9,
    "tenth": 10,
    "last": -1,
}
STOP = {
    "the",
    "a",
    "an",
    "on",
    "in",
    "of",
    "to",
    "at",
    "for",
    "please",
    "that",
    "this",
    "it",
    "one",
    "item",
    "element",
    "named",
    "called",
    "labeled",
    "with",
    "list",
    "page",
    "screen",
    "window",
    "click",
    "open",
    "press",
    "tap",
}
INTERACTIVE = (
    TEXT_ROLES
    | BUTTON_ROLES
    | {
        "AXCell",
        "AXRow",
        "AXMenuBarItem",
        "AXDisclosureTriangle",
        "AXImage",
        "AXStaticText",
        "cell",
        "row",
        "slider",
        "text",
    }
)
VISUAL_NOUNS = {"thumbnail", "video", "photo", "picture", "image", "card", "poster", "preview"}
VISUAL_ITEM_ROLES = {"AXLink", "link", "AXRow", "row", "AXCell", "cell", "AXImage", "image", "card"}


def words(text: str) -> list[str]:
    out = []
    for w in re.findall(r"[a-z0-9]+", text.lower()):
        out.append(w[:-1] if len(w) > 3 and w.endswith("s") and not w.endswith("ss") else w)
    return out


@dataclass
class Found:
    x: int
    y: int
    label: str
    via: str  # "ax" | "grounder:<name>"
    ms: float
    score: float = 1.0
    role: str = ""

    def as_dict(self) -> dict[str, Any]:
        return {"x": self.x, "y": self.y, "label": self.label, "via": self.via, "ms": round(self.ms, 1)}


def candidate_text(c: dict) -> str:
    return " ".join(str(c.get(k) or "") for k in ("title", "label", "placeholder", "id", "value"))


def describe(c: dict) -> str:
    name = next((c[k] for k in ("title", "label", "placeholder", "id") if c.get(k)), "")
    return f"{c.get('role', '')} '{name}'".strip()


def _matched_words(target_words: list[str], c: dict) -> list[str]:
    cw = set(words(candidate_text(c)))
    return [w for w in target_words if w in cw or any(x.startswith(w) or w.startswith(x) for x in cw if len(x) > 2)]


def score_candidate(target_words: list[str], roles: set[str] | None, c: dict) -> float:
    if not target_words:
        s = 0.6 if roles else 0.0
    else:
        s = len(_matched_words(target_words, c)) / len(target_words)
    role = c.get("role", "")
    if roles:
        s = s + 0.3 if role in roles else s * 0.5
    if role in ("AXStaticText", "text"):
        s *= 0.8
    elif role not in INTERACTIVE:
        s *= 0.6
    if c.get("w", 1) <= 0 or c.get("h", 1) <= 0:
        s = 0.0
    return min(s, 1.0)


def match_ax(target: str, candidates: list[dict], threshold: float = 0.5) -> tuple[dict, float] | None:
    """Best AX candidate for a description, with ordinals ("second result")."""
    toks = words(target)
    ordinal = next((ORDINALS[t] for t in toks if t in ORDINALS), None)
    roles: set[str] | None = None
    for t in toks:
        if t in ROLE_WORDS:
            roles = (roles or set()) | ROLE_WORDS[t]
    content = [t for t in toks if t not in STOP and t not in ORDINALS and t not in ROLE_WORDS]
    has_visual = any(w in VISUAL_NOUNS for w in content)
    has_non_visual = any(w not in VISUAL_NOUNS for w in content)
    scored: list[tuple[float, dict]] = []
    for c in candidates:
        s = score_candidate(content, roles, c)
        if s <= 0:
            continue
        if has_visual:
            matched = _matched_words(content, c)
            if matched and all(w in VISUAL_NOUNS for w in matched):
                if has_non_visual or c.get("role", "") not in VISUAL_ITEM_ROLES:
                    continue
        scored.append((s, c))
    if not scored:
        return None
    best = max(s for s, _ in scored)
    if best < threshold:
        return None
    if ordinal is None:
        # Equal matches: what sits in an open menu, popover, sheet or dialog
        # wins (it is on top; the one behind may be covered), then the higher.
        s, c = max(scored, key=lambda sc: (sc[0], bool(sc[1].get("layer")), -sc[1].get("y", 0)))
        return c, s
    # Ordinals: among good matches, keep the most common role (rows of
    # results rather than the heading that also says "results"), then count
    # in reading order.
    group = [(s, c) for s, c in scored if s >= best - 0.15]
    counts: dict[str, int] = {}
    for _, c in group:
        counts[c.get("role", "")] = counts.get(c.get("role", ""), 0) + 1
    role = max(counts, key=lambda r: (counts[r], r in INTERACTIVE and r not in ("AXStaticText", "text")))
    group = sorted(
        (c for _, c in group if c.get("role", "") == role), key=lambda c: (round(c.get("y", 0) / 8), c.get("x", 0))
    )
    if not group:
        return None
    i = len(group) - 1 if ordinal == -1 else ordinal - 1
    if i >= len(group):
        return None
    if has_visual and len(group) < 2:
        matched = _matched_words(content, group[i])
        if matched and all(w in VISUAL_NOUNS for w in matched):
            return None
    return group[i], best


GEMINI_GROUNDER_FALLBACKS = (
    "gemini-3.1-flash-lite",
    "gemini-3.5-flash-lite",
    "gemini-3-flash-preview",
    "gemini-4-hydrogen",
)
GROUNDER_ATTEMPT_TIMEOUT_S = 4.0


class ProviderGrounder:
    """Ask a vision model for one `click X Y` line on the newest frame.

    Works with `gemini-computer-use:<model>` (native computer-use actions on
    a 0-999 grid, mapped back to frame pixels by the adapter), any provider
    that takes images, and local servers (MLX via `mlx_vlm.server` or LM
    Studio) through `openai-compatible:` / `lmstudio:` specs.
    """

    def __init__(self, spec: str, config):
        from ..providers import get_provider

        self.spec = spec
        self._config = config
        self.provider = get_provider(spec, config)
        self.name = spec
        self.calls = 0
        self.input_tokens = 0
        self.output_tokens = 0
        self._cooldown_until: dict[str, float] = {}

    def _candidate_specs(self) -> list[str]:
        spec = getattr(self, "spec", "")
        vendor, _, model = spec.partition(":")
        if vendor.lower() not in {"gemini", "google"} or getattr(self, "_config", None) is None:
            return [spec]
        ordered = [spec] + [f"gemini:{m}" for m in GEMINI_GROUNDER_FALLBACKS if m != model.removeprefix("models/")]
        cooldowns = getattr(self, "_cooldown_until", None) or {}
        mono = time.monotonic()
        healthy = [s for s in ordered if cooldowns.get(s, 0.0) <= mono]
        return healthy or [min(ordered, key=lambda s: cooldowns.get(s, 0.0))]

    async def _run_vision_prompt(
        self, system: str, prompt: str, frame: Frame, *, max_tokens: int = 512
    ) -> tuple[str, bool]:
        """Run a vision prompt across fallback candidates with cooldown/timeout handling.
        Returns (response_text, uses_norm1000_grid)."""
        from ..commands import NORM1000, coordinate_space
        from ..providers import get_provider

        base_spec = getattr(self, "spec", "")
        candidates = self._candidate_specs()
        cooldowns = getattr(self, "_cooldown_until", None)
        config = getattr(self, "_config", None)
        text = ""
        active_provider = self.provider
        grid = coordinate_space(active_provider) == NORM1000
        msgs = [Message("system", system), Message("user", prompt)]
        for idx, cand_spec in enumerate(candidates):
            if cand_spec == base_spec:
                active_provider = self.provider
            elif config is not None:
                active_provider = get_provider(cand_spec, config)
            grid = coordinate_space(active_provider) == NORM1000
            succeeded = False
            # Fail over immediately when fallback models exist; only retry single-provider grounders.
            max_attempts = 2 if len(candidates) == 1 else 1
            for attempt in range(max_attempts):
                text = ""
                self.calls += 1
                try:
                    async with asyncio.timeout(GROUNDER_ATTEMPT_TIMEOUT_S):
                        async for chunk in active_provider.stream(msgs, images=[frame], max_tokens=max_tokens):
                            text += chunk
                    succeeded = True
                    break
                except Exception as exc:
                    is_timeout = isinstance(exc, TimeoutError)
                    low = str(exc).lower()
                    is_404 = "http 404" in low or "not_found" in low or "no longer available" in low
                    is_rate_or_load = is_timeout or any(
                        tok in low
                        for tok in (
                            "http 429",
                            "http 503",
                            "quota",
                            "resource_exhausted",
                            "rate limit",
                            "exceeded",
                            "high demand",
                        )
                    )
                    if (is_404 or is_rate_or_load) and cooldowns is not None:
                        cooldowns[cand_spec] = time.monotonic() + (300.0 if is_404 else 60.0)
                        if idx + 1 < len(candidates):
                            break
                    delay = None if is_timeout else blip_delay(exc)
                    if (
                        attempt + 1 < max_attempts
                        and delay is not None
                        and not (is_rate_or_load and idx + 1 < len(candidates))
                    ):
                        await asyncio.sleep(min(delay, 1.5))
                        continue
                    if idx + 1 < len(candidates) and (is_404 or is_rate_or_load):
                        break
                    if is_timeout and not str(exc):
                        raise TimeoutError(f"timed out after {GROUNDER_ATTEMPT_TIMEOUT_S:.1f}s") from exc
                    raise
            if succeeded:
                if cand_spec != base_spec:
                    self.spec = cand_spec
                    self.name = cand_spec
                    self.provider = active_provider
                break
        t = getattr(active_provider, "timing", None)
        self.input_tokens += getattr(t, "input_tokens", 0) or 0
        self.output_tokens += getattr(t, "output_tokens", 0) or 0
        return text, grid

    async def verify(self, question: str, frame: Frame) -> tuple[bool | None, str]:
        """Real-time vision yes/no verifier for `tool_check` when no remote decider is set."""
        text, _ = await self._run_vision_prompt(
            "You are a precise screen verifier. Answer with YES or NO first, then a brief reason (max 12 words).",
            f"Looking only at this screenshot, answer: {question}",
            frame,
            max_tokens=512,
        )
        clean = " ".join((text or "").strip().split())
        m = re.match(r"^(yes|no)\b[,:.\-\s]*(.*)$", clean, re.I)
        if not m:
            return None, clean[:120]
        return m.group(1).lower() == "yes", (m.group(2).strip() or m.group(1).lower())[:120]

    async def locate(self, target: str, frame: Frame) -> tuple[int, int] | None:
        from ..commands import GRID, NORM1000, PIXELS, coordinate_space, grid_to_frame

        grid = coordinate_space(self.provider) == NORM1000
        units = (
            f"on a 0-{GRID} grid (0 0 top-left, {GRID} {GRID} bottom-right)"
            if grid
            else f"in screenshot pixels (the screenshot is {frame.width}x{frame.height})"
        )
        prompt = (
            f"Click the center of: {target}.\n"
            f'Reply with exactly one line `click X Y` {units}, or `say "not found"` if it is not visible.'
        )
        text, grid = await self._run_vision_prompt(
            "You are a GUI grounding model. Output one command line only.",
            prompt,
            frame,
            max_tokens=512,
        )
        space = NORM1000 if grid else PIXELS
        for p in parse_all(text, width=frame.width, height=frame.height, space=space):
            if isinstance(p, Command) and p.verb in POINTER and "x" in p.args:
                return int(p.args["x"]), int(p.args["y"])
        # Fallback for wrapped markdown/punctuation or `click (x, y)` / `click x=.. y=..`.
        for line in text.splitlines():
            clean = line.strip().strip("`*")
            if not clean or re.match(r"^(?:say|note)\b", clean, re.I):
                continue
            m = re.search(
                r"\b(click|double|move)\s*(?:\(\s*|\s+)(?:x\s*[:=]\s*)?(-?\d+(?:\.\d+)?)\s*[,;\s]+(?:y\s*[:=]\s*)?(-?\d+(?:\.\d+)?)",
                clean,
                re.I,
            )
            if not m:
                continue
            p = parse_line(
                f"{m.group(1).lower()} {m.group(2)} {m.group(3)}",
                width=GRID + 1 if grid else frame.width,
                height=GRID + 1 if grid else frame.height,
            )
            if grid and isinstance(p, Command):
                p = grid_to_frame(p, frame.width, frame.height)
            if isinstance(p, Command) and p.verb in POINTER and "x" in p.args:
                return int(p.args["x"]), int(p.args["y"])
        return None


AxQuery = Callable[[], Awaitable[list[dict] | None]]
AX_POLL_S = 0.12


class Resolver:
    """Tiers: AX fuzzy match (free, ms) -> a choice question over the numbered
    AX table (Decisions API, text only) -> pixel grounder on the frame."""

    def __init__(
        self,
        ax_query: AxQuery | None,
        grounder: ProviderGrounder | None,
        frame: Callable[[], Frame | None],
        chooser=None,
        max_choices: int = 40,
        *,
        elements: ElementStore | None = None,
        ring: FrameRing | None = None,
    ):
        self.ax_query = ax_query
        self.elements = elements
        self.ring = ring  # a changed frame wakes a pending AX retry
        self.grounder = grounder
        self.frame = frame
        self.chooser = chooser  # a Decider; None disables the choice tier
        self.max_choices = max_choices
        self.stats = {"ax": 0, "ax_choice": 0, "grounder": 0, "miss": 0}
        self.last_error: str | None = None
        self._grounder_cooldown_until: float = 0.0

    def _found(self, c: dict, via: str, t0: float, score: float) -> Found:
        return Found(
            int(c["x"] + c["w"] / 2),
            int(c["y"] + c["h"] / 2),
            describe(c),
            via,
            (time.perf_counter() - t0) * 1000,
            score,
            c.get("role", ""),
        )

    async def _choose(self, target: str, cands: list[dict]) -> dict | None:
        from ..decide.base import Question

        if getattr(self.chooser, "name", "") == "local":
            return None
        usable = [c for c in cands if c.get("w", 0) > 0 and c.get("h", 0) > 0][: self.max_choices]
        if not usable:
            return None
        # Reading order, numbered, so "second" and "below X" are answerable.
        usable.sort(key=lambda c: (round(c.get("y", 0) / 8), c.get("x", 0)))
        options = [
            f"{i + 1}. {describe(c)}" + (f" = {c['value'][:40]!r}" if c.get("value") else "")
            for i, c in enumerate(usable)
        ]
        options.append("none of these")
        q = Question(
            name="target",
            kind="choice",
            instructions=f"Elements of the app on screen, in reading order (top to bottom). Which one does the user mean by: {target!r}?",
            options=options,
        )
        try:
            async with asyncio.timeout(6):
                answers = await self.chooser.decide([q])
        except Exception:
            return None
        a = answers[0] if answers else None
        if a is None or not a.choice or a.choice == "none of these":
            return None
        p = (a.probabilities or {}).get(a.choice, a.confidence if a.confidence is not None else 1.0)
        if p is not None and p < 0.4:
            return None
        return usable[options.index(a.choice)] if a.choice in options else None

    async def _matching_table(self, target: str, previous: ElementTable | None) -> None:
        while True:
            previous = await self.elements.next_table(previous)
            if match_ax(target, list(previous.elements.values())):
                return

    async def _wait_for_retry(self, target: str, previous: ElementTable | None, delay: float, seq: int) -> None:
        """Wait up to `delay` for a reason to query AX again: a pushed table
        that matches (never act on its coordinates) or a changed screen frame
        after `seq` (public #71: the control usually appears with the frame,
        so the retry runs then instead of at the end of a fixed delay)."""
        waits = []
        if self.elements is not None:
            waits.append(self._matching_table(target, previous))
        if self.ring is not None:
            waits.append(self.ring.wait_for(lambda f: f.seq > seq and f.changed, timeout=delay))
        if not waits:
            await asyncio.sleep(delay)
            return
        tasks = [asyncio.ensure_future(w) for w in waits]
        try:
            # The table can be truncated or the client may not push one: the delay still bounds the wait.
            await asyncio.wait(tasks, timeout=delay, return_when=asyncio.FIRST_COMPLETED)
        finally:
            for t in tasks:
                t.cancel()
            await asyncio.gather(*tasks, return_exceptions=True)

    async def find(self, target: str, *, wait_s: float = 0.08) -> Found | None:
        """AX first (retrying briefly: the element may be about to appear),
        then the grounder."""
        t0 = time.perf_counter()
        deadline = t0 + wait_s
        self.last_error = None
        cands: list[dict] | None = None
        while self.ax_query is not None:
            # A table can arrive while the client is answering ax.query.
            previous = self.elements.latest if self.elements is not None else None
            seq = self.ring.seq if self.ring is not None else 0  # a frame during the query wakes the retry
            cands = await self.ax_query()
            if cands is None:  # client cannot answer AX queries
                break
            m = match_ax(target, cands)
            if m:
                c, s = m
                self.stats["ax"] += 1
                return self._found(c, "ax", t0, s)
            if cands == [] and self.elements is None and self.grounder is not None:
                break
            remaining = deadline - time.perf_counter()
            if remaining <= 0:
                break
            await self._wait_for_retry(target, previous, min(AX_POLL_S, remaining), seq)
        if cands and self.chooser is not None:
            c = await self._choose(target, cands)
            if c is not None:
                self.stats["ax_choice"] += 1
                return self._found(c, "ax+choice", t0, 0.8)
        frame = self.frame()
        if self.grounder is not None and frame is not None:
            if time.monotonic() < self._grounder_cooldown_until:
                self.last_error = f"grounding paused after rate limit ({self.grounder.name})"
                self.stats["miss"] += 1
                return None
            try:
                async with asyncio.timeout(8.0):
                    pt = await self.grounder.locate(target, frame)
            except Exception as exc:
                why = (
                    next_step(exc)
                    or str(exc)
                    or (
                        "timed out waiting for vision grounder" if isinstance(exc, TimeoutError) else type(exc).__name__
                    )
                )
                low = f"{exc} {why}".lower()
                if any(
                    tok in low
                    for tok in ("429", "503", "quota", "resource_exhausted", "rate limit", "exceeded", "high demand")
                ):
                    self._grounder_cooldown_until = time.monotonic() + 30.0
                self.last_error = f"grounding failed ({self.grounder.name}): {why[:180]}"
                print(
                    f"grounding failed ({self.grounder.name}) for {target!r}: {why[:180]}", file=sys.stderr, flush=True
                )
                pt = None
            if pt:
                self.stats["grounder"] += 1
                return Found(
                    pt[0], pt[1], target, f"grounder:{self.grounder.name}", (time.perf_counter() - t0) * 1000, 0.7
                )
        self.stats["miss"] += 1
        return None
