"""Zero-dependency Windows volume control for system audio and Spotify in-app volume.

Fixes two repeated failure modes:
1) Trying to drag tiny/muted video or Spotify sliders with vision grounding.
2) Leaving Spotify muted at 0% in-app even when Windows master volume is 100%.
"""

from __future__ import annotations

import re
import sys
import time
from dataclasses import dataclass
from typing import Callable

VK_VOLUME_MUTE = 0xAD
VK_VOLUME_DOWN = 0xAE
VK_VOLUME_UP = 0xAF
VK_CONTROL = 0x11
VK_SHIFT = 0x10
VK_UP = 0x26
VK_DOWN = 0x28
KEYEVENTF_KEYUP = 0x0002

_POLITE_PREFIX = re.compile(r"^(?:please\s+|hey\s+voxis[,\s]+|voxis[,\s]+|can\s+you\s+|could\s+you\s+)+", re.I)
_TRAILING = re.compile(r"(?:\s+please|\s+right\s+now|\s+now)+[.!]*$", re.I)
_APP_TARGET = re.compile(r"\b(spotify|youtube)\b", re.I)
_PCT = re.compile(r"\b(\d{1,3})\s*(?:%|percent)?\b")


@dataclass(frozen=True)
class VolumeCommand:
    action: str  # max | min | set | up | down | mute | unmute
    percent: int | None = None
    app: str | None = None


def extract_volume_command(text: str) -> VolumeCommand | None:
    """Parse direct spoken volume commands; return None for unrelated or multi-step phrases."""
    if not isinstance(text, str):
        return None
    s = _POLITE_PREFIX.sub("", text.strip())
    s = _TRAILING.sub("", s).strip().rstrip(" .!")
    if not s or "\n" in s or len(s) > 90:
        return None
    low = " ".join(s.lower().split())
    if re.search(r"\b(and|then|after|before)\b|[,;!?]", low):
        return None
    app_m = _APP_TARGET.search(low)
    app = app_m.group(1).lower() if app_m else None

    if "volume" not in low and low not in (
        "mute",
        "unmute",
        "toggle mute",
        "louder",
        "quieter",
        "max volume",
        "full volume",
    ):
        if not re.match(r"^(?:mute|unmute)\s+(?:spotify|youtube|the\s+music|the\s+video|the\s+song|it)$", low):
            return None

    if re.search(r"\b(unmute)\b", low):
        return VolumeCommand("unmute", app=app)
    if re.search(r"\b(mute)\b", low):
        return VolumeCommand("mute", app=app)
    if re.search(r"\b(max|maximum|full|loudest|all\s+the\s+way\s+up|maximize)\b", low) or re.search(r"\b100\b", low):
        return VolumeCommand("max", percent=100, app=app)
    if re.search(r"\b(min|minimum|lowest|all\s+the\s+way\s+down|minimize|zero|silent)\b", low):
        return VolumeCommand("min", percent=0, app=app)
    if re.search(r"\b(set|put|turn|volume)\b", low) and (pm := _PCT.search(low)):
        pct = int(pm.group(1))
        if 0 <= pct <= 100:
            return VolumeCommand("set", percent=pct, app=app)
    if re.search(r"\b(up|louder|higher|increase|raise|boost)\b", low):
        return VolumeCommand("up", app=app)
    if re.search(r"\b(down|quieter|lower|decrease|reduce|softer)\b", low):
        return VolumeCommand("down", app=app)
    return None


def _tap_key_win32(vk: int, count: int = 1, *, ctrl: bool = False, shift: bool = False) -> None:
    if sys.platform != "win32" or count <= 0:
        return
    import ctypes

    user32 = ctypes.windll.user32
    if ctrl:
        user32.keybd_event(VK_CONTROL, 0, 0, 0)
    if shift:
        user32.keybd_event(VK_SHIFT, 0, 0, 0)
    try:
        for _ in range(count):
            user32.keybd_event(vk, 0, 0, 0)
            user32.keybd_event(vk, 0, KEYEVENTF_KEYUP, 0)
    finally:
        if shift:
            user32.keybd_event(VK_SHIFT, 0, KEYEVENTF_KEYUP, 0)
        if ctrl:
            user32.keybd_event(VK_CONTROL, 0, KEYEVENTF_KEYUP, 0)


def _focus_spotify_win32() -> bool:
    if sys.platform != "win32":
        return False
    import ctypes

    from . import win_close

    wins = win_close.select_windows_to_close("Spotify", win_close.list_open_windows())
    if not wins:
        return False
    user32 = ctypes.windll.user32
    hwnd = wins[0].hwnd
    user32.ShowWindow(hwnd, 9)  # SW_RESTORE if minimized
    user32.SetForegroundWindow(hwnd)
    time.sleep(0.05)
    return True


def apply_volume(
    action: str,
    percent: int | None = None,
    app: str | None = None,
    *,
    frontmost_app: str | None = None,
    tap_fn: Callable[..., None] | None = None,
    focus_spotify_fn: Callable[[], bool] | None = None,
) -> dict:
    """Adjust Windows system volume and (when active/named) Spotify's in-app volume."""
    act = (action or "").strip().lower()
    if act not in ("max", "min", "set", "up", "down", "mute", "unmute"):
        return {"ok": False, "error": f"invalid volume action {action!r}"}
    if act == "set":
        if percent is None:
            return {"ok": False, "error": "set requires percent 0..100"}
        pct = max(0, min(100, int(percent)))
    elif act == "max":
        pct = 100
    elif act == "min":
        pct = 0
    else:
        pct = None

    tap = tap_fn or _tap_key_win32
    focus_spotify = focus_spotify_fn or _focus_spotify_win32

    # 1) Windows system master volume (VK_VOLUME_UP clears mute on Windows automatically).
    if act == "max":
        tap(VK_VOLUME_UP, 50)
    elif act == "min":
        tap(VK_VOLUME_DOWN, 50)
    elif act == "set":
        tap(VK_VOLUME_DOWN, 50)
        up_steps = round(pct / 2)
        if up_steps > 0:
            tap(VK_VOLUME_UP, up_steps)
    elif act == "up":
        tap(VK_VOLUME_UP, 6)
    elif act == "down":
        tap(VK_VOLUME_DOWN, 6)
    elif act == "unmute":
        # Up+Down guarantees unmuted without accidentally toggling an unmuted device into mute.
        tap(VK_VOLUME_UP, 1)
        tap(VK_VOLUME_DOWN, 1)
    elif act == "mute":
        tap(VK_VOLUME_MUTE, 1)

    # 2) Spotify desktop in-app volume (independent of Windows master volume; Ctrl+Up unmutes + +5%/press).
    target_low = (app or "").strip().lower()
    front_low = (frontmost_app or "").strip().lower()
    touch_spotify = target_low == "spotify" or "spotify" in front_low
    spotify_applied = False
    if touch_spotify:
        focused = "spotify" in front_low or focus_spotify()
        if focused:
            if act == "max":
                tap(VK_UP, 20, ctrl=True)
            elif act == "min":
                tap(VK_DOWN, 20, ctrl=True)
            elif act == "set":
                tap(VK_DOWN, 20, ctrl=True)
                sp_steps = round(pct / 5)
                if sp_steps > 0:
                    tap(VK_UP, sp_steps, ctrl=True)
            elif act == "up":
                tap(VK_UP, 4, ctrl=True)
            elif act == "down":
                tap(VK_DOWN, 4, ctrl=True)
            elif act == "unmute":
                tap(VK_UP, 1, ctrl=True)
            elif act == "mute":
                tap(VK_DOWN, 1, ctrl=True, shift=True)
            spotify_applied = True

    out: dict = {"ok": True, "action": act, "system_applied": True, "spotify_applied": spotify_applied}
    if pct is not None:
        out["percent"] = pct
    return out
