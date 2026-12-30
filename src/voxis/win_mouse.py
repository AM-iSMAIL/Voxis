"""Zero-dependency Windows mouse sensitivity/acceleration and side-button macro bindings.

Notes:
- Hardware sensor DPI lives in each mouse's onboard firmware/vendor app; Windows
  exposes OS pointer speed (1..20, default 10) and Enhance Pointer Precision
  (acceleration) via SystemParametersInfoW.
- Button macros bind extra mouse buttons (xbutton1/mouse4, xbutton2/mouse5,
  middle/mouse3) or named custom shortcuts to Voxis `act` lines stored in
  ~/.voxis/macros.json. Zero third-party drivers or installs; never swallows OS clicks.
"""

from __future__ import annotations

import json
import os
import re
import sys
import tempfile
import threading
from pathlib import Path
from typing import Any

SPI_GETMOUSE = 0x0003
SPI_SETMOUSE = 0x0004
SPI_GETMOUSESPEED = 0x0070
SPI_SETMOUSESPEED = 0x0071
SPIF_UPDATEINIFILE = 0x0001
SPIF_SENDCHANGE = 0x0002

BUTTON_VKS: dict[str, int] = {
    "xbutton1": 0x05,
    "xbutton2": 0x06,
    "middle": 0x04,
}
_BUTTON_ALIASES: dict[str, str] = {
    "xbutton1": "xbutton1",
    "mouse4": "xbutton1",
    "button4": "xbutton1",
    "side1": "xbutton1",
    "back": "xbutton1",
    "xbutton2": "xbutton2",
    "mouse5": "xbutton2",
    "button5": "xbutton2",
    "side2": "xbutton2",
    "forward": "xbutton2",
    "middle": "middle",
    "mouse3": "middle",
    "button3": "middle",
    "wheel": "middle",
}
_NAME_RE = re.compile(r"^[A-Za-z0-9 _-]{1,32}$")
_MAX_MACROS = 32
_MAX_LINES = 8
_IO_LOCK = threading.Lock()
_CACHE: dict[Path, tuple[tuple[int, int], list[dict[str, Any]]]] = {}


def default_macros_path() -> Path:
    return Path.home() / ".voxis" / "macros.json"


def normalize_button(button: str | None) -> str | None:
    raw = "".join(ch for ch in (button or "").strip().lower() if ch.isalnum())
    if not raw:
        return None
    return _BUTTON_ALIASES.get(raw)


def _norm_name(name: str) -> str:
    return " ".join((name or "").strip().lower().split())


def get_mouse_settings() -> dict[str, Any]:
    if sys.platform != "win32":
        return {"ok": False, "error": "Windows only"}
    import ctypes

    user32 = ctypes.windll.user32
    speed = ctypes.c_uint(0)
    if not user32.SystemParametersInfoW(SPI_GETMOUSESPEED, 0, ctypes.byref(speed), 0):
        return {"ok": False, "error": "SPI_GETMOUSESPEED failed"}
    params = (ctypes.c_int * 3)()
    accel = None
    if user32.SystemParametersInfoW(SPI_GETMOUSE, 0, params, 0):
        accel = bool(params[2])
    return {
        "ok": True,
        "speed": int(speed.value),
        "enhance_precision": accel,
        "note": "OS pointer speed 1..20 (default 10); sensor DPI is controlled by mouse firmware/vendor app.",
    }


def set_mouse_speed(speed: int) -> dict[str, Any]:
    if sys.platform != "win32":
        return {"ok": False, "error": "Windows only"}
    import ctypes

    clamped = max(1, min(20, int(speed)))
    flags = SPIF_UPDATEINIFILE | SPIF_SENDCHANGE
    if not ctypes.windll.user32.SystemParametersInfoW(SPI_SETMOUSESPEED, 0, ctypes.c_void_p(clamped), flags):
        return {"ok": False, "error": f"SPI_SETMOUSESPEED({clamped}) failed"}
    return {"ok": True, "speed": clamped, "note": "Windows pointer speed updated (1..20, default 10)."}


def set_enhance_precision(enabled: bool) -> dict[str, Any]:
    if sys.platform != "win32":
        return {"ok": False, "error": "Windows only"}
    import ctypes

    user32 = ctypes.windll.user32
    params = (ctypes.c_int * 3)()
    if not user32.SystemParametersInfoW(SPI_GETMOUSE, 0, params, 0):
        return {"ok": False, "error": "SPI_GETMOUSE failed"}
    params[2] = 1 if enabled else 0
    flags = SPIF_UPDATEINIFILE | SPIF_SENDCHANGE
    if not user32.SystemParametersInfoW(SPI_SETMOUSE, 0, params, flags):
        return {"ok": False, "error": "SPI_SETMOUSE failed"}
    return {"ok": True, "enhance_precision": bool(enabled)}


def apply_mouse_setting(op: str, speed: int | None = None) -> dict[str, Any]:
    act = (op or "get_mouse").strip().lower()
    if act == "get_mouse":
        return get_mouse_settings()
    if act == "default_speed":
        return set_mouse_speed(10)
    if act == "set_speed":
        if speed is None:
            return {"ok": False, "error": "speed (1..20) is required"}
        return set_mouse_speed(speed)
    if act in ("faster", "slower"):
        cur = get_mouse_settings()
        if not cur.get("ok"):
            return cur
        delta = 2 if act == "faster" else -2
        return set_mouse_speed(int(cur["speed"]) + delta)
    if act == "raw_precision":
        return set_enhance_precision(False)
    if act == "enhance_precision":
        return set_enhance_precision(True)
    if act == "open_settings":
        if sys.platform == "win32":
            os.startfile("ms-settings:mousetouchpad")
        return {"ok": True, "opened": "ms-settings:mousetouchpad"}
    return {"ok": False, "error": f"unknown mouse setting op {op!r}"}


def _load_unlocked(path: Path) -> list[dict[str, Any]]:
    rp = path.resolve()
    try:
        st = rp.stat()
        sig = (st.st_mtime_ns, st.st_size)
    except OSError:
        _CACHE.pop(rp, None)
        return []
    cached = _CACHE.get(rp)
    if cached is not None and cached[0] == sig:
        return [dict(m, lines=list(m["lines"])) for m in cached[1]]
    try:
        data = json.loads(rp.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return []
    rows = data.get("macros") if isinstance(data, dict) else None
    out = (
        [r for r in rows if isinstance(r, dict) and r.get("name") and isinstance(r.get("lines"), list)]
        if isinstance(rows, list)
        else []
    )
    _CACHE[rp] = (sig, [dict(m, lines=list(m["lines"])) for m in out])
    return out


def _save_unlocked(macros: list[dict[str, Any]], path: Path) -> None:
    rp = path.resolve()
    rp.parent.mkdir(parents=True, exist_ok=True)
    capped = macros[:_MAX_MACROS]
    payload = json.dumps({"version": 1, "macros": capped}, indent=2, ensure_ascii=False)
    fd, tmp = tempfile.mkstemp(prefix=".macros-", suffix=".tmp", dir=str(rp.parent))
    try:
        with os.fdopen(fd, "w", encoding="utf-8", newline="\n") as fp:
            fp.write(payload)
        os.replace(tmp, rp)
        try:
            st = rp.stat()
            _CACHE[rp] = ((st.st_mtime_ns, st.st_size), [dict(m, lines=list(m["lines"])) for m in capped])
        except OSError:
            _CACHE.pop(rp, None)
    except Exception:
        try:
            os.unlink(tmp)
        except OSError:
            pass
        raise


def list_macros(path: Path | None = None) -> list[dict[str, Any]]:
    p = Path(path) if path is not None else default_macros_path()
    with _IO_LOCK:
        return _load_unlocked(p)


def save_macro(name: str, lines: list[str], button: str = "", *, path: Path | None = None) -> dict[str, Any]:
    clean_name = " ".join((name or "").strip().split())
    if not _NAME_RE.match(clean_name):
        return {"ok": False, "error": "macro name must be 1-32 alphanumeric/space/-/_ chars"}
    clean_lines = [str(l).strip()[:200] for l in (lines or []) if str(l).strip()][:_MAX_LINES]
    if not clean_lines:
        return {"ok": False, "error": "macro needs at least 1 command line"}
    from .commands import VERBS, VERB_ALIASES, Rejected, parse_line

    for line in clean_lines:
        verb = line.split(None, 1)[0].lower()
        if verb not in VERBS and verb not in VERB_ALIASES:
            return {"ok": False, "error": f"invalid macro command {line!r}"}
        if "@" not in line:
            parsed = parse_line(line)
            if parsed is None or isinstance(parsed, Rejected):
                return {"ok": False, "error": f"invalid macro command {line!r}"}
    btn = normalize_button(button)
    if (button or "").strip() and btn is None:
        return {
            "ok": False,
            "error": f"unsupported button {button!r} (use xbutton1/mouse4, xbutton2/mouse5, or middle)",
        }
    p = Path(path) if path is not None else default_macros_path()
    key = _norm_name(clean_name)
    entry = {"name": clean_name, "button": btn, "lines": clean_lines}
    with _IO_LOCK:
        macros = _load_unlocked(p)
        # Keep button bindings unique and overwrite same-name macros.
        macros = [m for m in macros if _norm_name(str(m.get("name"))) != key and not (btn and m.get("button") == btn)]
        macros.insert(0, entry)
        _save_unlocked(macros, p)
    return {"ok": True, "macro": entry}


def delete_macro(name_or_button: str, *, path: Path | None = None) -> dict[str, Any]:
    raw = (name_or_button or "").strip()
    if not raw:
        return {"ok": False, "error": "macro name or button is required"}
    key = _norm_name(raw)
    btn = normalize_button(raw)
    p = Path(path) if path is not None else default_macros_path()
    with _IO_LOCK:
        macros = _load_unlocked(p)
        kept = [m for m in macros if _norm_name(str(m.get("name"))) != key and not (btn and m.get("button") == btn)]
        removed = len(macros) - len(kept)
        if removed:
            _save_unlocked(kept, p)
    return {"ok": True, "removed": removed}


def get_macro(name_or_button: str, *, path: Path | None = None) -> dict[str, Any] | None:
    key = _norm_name(name_or_button)
    btn = normalize_button(name_or_button)
    for m in list_macros(path):
        if _norm_name(str(m.get("name"))) == key or (btn and m.get("button") == btn):
            return m
    return None


def button_bindings(path: Path | None = None) -> dict[str, list[str]]:
    return {str(m["button"]): list(m["lines"]) for m in list_macros(path) if m.get("button") in BUTTON_VKS}


def poll_button_edges(prev_down: set[str], cur_down: set[str]) -> list[str]:
    return sorted(cur_down - prev_down)


def read_pressed_buttons(buttons: set[str]) -> set[str]:
    if sys.platform != "win32" or not buttons:
        return set()
    import ctypes

    get_state = ctypes.windll.user32.GetAsyncKeyState
    return {b for b in buttons if (vk := BUTTON_VKS.get(b)) is not None and (get_state(vk) & 0x8000)}
