"""Targeted, graceful Windows app closer (WM_CLOSE matched by process exe stem).

Matches the owning executable stem (never arbitrary window titles, so an editor
with "spotify_fix.py" in its title bar is never closed when the user says
"close Spotify"). Resolves Store/UWP ApplicationFrameWindow frames through
their CoreWindow child PID, skips Voxis itself and critical Windows processes,
and restricts Explorer closing strictly to folder windows.
"""

from __future__ import annotations

import sys
from dataclasses import dataclass
import re
from typing import Callable

WM_CLOSE = 0x0010
GW_OWNER = 4
WS_EX_TOOLWINDOW = 0x00000080
WS_EX_APPWINDOW = 0x00040000
PROCESS_QUERY_LIMITED_INFORMATION = 0x1000
GWL_EXSTYLE = -20

BLOCKED_STEMS = frozenset(
    {
        "voxis",
        "voxisapp",
        "voxiswindows",
        "csrss",
        "wininit",
        "winlogon",
        "services",
        "lsass",
        "dwm",
        "smss",
        "svchost",
        "sihost",
        "taskhostw",
        "conhost",
        "fontdrvhost",
        "searchhost",
        "shellexperiencehost",
        "startmenuexperiencehost",
        "applicationframehost",
    }
)
FOLDER_CLASSES = frozenset({"CabinetWClass", "ExploreWClass"})

_APP_ALIASES: dict[str, tuple[str, ...]] = {
    "edge": ("msedge",),
    "microsoftedge": ("msedge",),
    "chrome": ("chrome",),
    "googlechrome": ("chrome",),
    "brave": ("brave",),
    "bravebrowser": ("brave",),
    "firefox": ("firefox",),
    "mozillafirefox": ("firefox",),
    "opera": ("opera",),
    "vivaldi": ("vivaldi",),
    "vscode": ("code",),
    "visualstudiocode": ("code",),
    "antigravity": ("antigravity",),
    "antigravityide": ("antigravity",),
    "terminal": ("windowsterminal", "wt"),
    "windowsterminal": ("windowsterminal", "wt"),
    "fileexplorer": ("explorer",),
    "explorer": ("explorer",),
    "settings": ("systemsettings",),
    "windowssettings": ("systemsettings",),
    "microsoftstore": ("winstoreapp",),
    "store": ("winstoreapp",),
    "calculator": ("calculatorapp", "calc"),
    "calc": ("calculatorapp", "calc"),
    "notepad": ("notepad",),
    "paint": ("mspaint",),
    "mspaint": ("mspaint",),
    "spotify": ("spotify",),
    "discord": ("discord",),
    "telegram": ("telegram",),
    "telegramdesktop": ("telegram",),
    "whatsapp": ("whatsapp", "whatsapproot"),
    "vlc": ("vlc",),
    "vlcmediaplayer": ("vlc",),
    "zoom": ("zoom",),
    "obsidian": ("obsidian",),
    "notion": ("notion",),
    "slack": ("slack",),
    "steam": ("steam",),
    "postman": ("postman",),
    "word": ("winword",),
    "excel": ("excel",),
    "powerpoint": ("powerpnt",),
    "cmd": ("cmd",),
    "commandprompt": ("cmd",),
    "powershell": ("powershell", "pwsh"),
    "pwsh": ("pwsh",),
}

_POLITE_PREFIX = re.compile(r"^(?:please\s+|hey\s+voxis[,\s]+|voxis[,\s]+|can\s+you\s+|could\s+you\s+)+", re.I)
_TRAILING_FILLER = re.compile(r"(?:\s+please|\s+right\s+now|\s+now)+[.!]*$", re.I)
_CLOSE_VERB = re.compile(r"^(?:close|quit|exit|shut\s+down)\s+(.+)$", re.I)
_TASKY = re.compile(r"\b(and|then|or|with|except|unless|after|before)\b|[,;!?]", re.I)
ACTIVE_TARGETS = frozenset(
    {
        "app",
        "application",
        "this app",
        "this application",
        "active app",
        "active application",
        "current app",
        "current application",
        "it",
    }
)
ALL_TARGETS = frozenset(
    {
        "everything",
        "all",
        "all apps",
        "all applications",
        "all open apps",
        "all windows",
        "all open windows",
        "every app",
        "every window",
    }
)
_GENERIC_TARGETS = frozenset(
    {
        "tab",
        "tabs",
        "this tab",
        "the tab",
        "current tab",
        "active tab",
        "all tabs",
        "window",
        "windows",
        "this window",
        "the window",
        "current window",
        "active window",
        "this",
        "that",
        "pc",
        "computer",
        "system",
        "laptop",
        "desktop",
        "screen",
        "voxis",
    }
)


@dataclass(frozen=True)
class TopWindow:
    hwnd: int
    pid: int
    exe_stem: str
    class_name: str
    title: str
    visible: bool = True
    is_tool: bool = False
    has_owner: bool = False


def norm_app(name: str) -> str:
    s = (name or "").strip().replace("\\", "/").rsplit("/", 1)[-1]
    if s.lower().endswith(".exe"):
        s = s[:-4]
    low = " ".join(s.lower().split())
    for prefix in ("the ", "my ", "a ", "an "):
        if low.startswith(prefix):
            low = low[len(prefix) :].strip()
    for suffix in (" application", " app", " browser", " desktop", " ide"):
        if low.endswith(suffix) and len(low) > len(suffix):
            low = low[: -len(suffix)].strip()
    return "".join(ch for ch in low if ch.isalnum())


def resolve_target_stems(query: str) -> tuple[str, ...]:
    raw_norm = "".join(ch for ch in (query or "").strip().lower().removesuffix(".exe") if ch.isalnum())
    stripped_norm = norm_app(query)
    for key in (raw_norm, stripped_norm):
        if key in _APP_ALIASES:
            return _APP_ALIASES[key]
    return (stripped_norm,) if stripped_norm else ()


def is_same_app(query: str, frontmost: str | None) -> bool:
    if not frontmost:
        return False
    want = resolve_target_stems(query)
    if not want:
        return False
    have = norm_app(frontmost)
    have_raw = "".join(ch for ch in frontmost.strip().lower().removesuffix(".exe") if ch.isalnum())
    return bool(have in want or have_raw in want or any(have_raw.startswith(w) for w in want if len(w) >= 4))


def extract_close_target(text: str) -> str | None:
    """Return the named app when `text` asks to close one specific app, else None."""
    if not isinstance(text, str):
        return None
    s = _POLITE_PREFIX.sub("", text.strip())
    s = _TRAILING_FILLER.sub("", s).strip().rstrip(" .!")
    if not s or "\n" in s or len(s) > 80:
        return None
    m = _CLOSE_VERB.match(s)
    if not m:
        return None
    raw_target = m.group(1).strip().strip('"').strip("'")
    if not raw_target or _TASKY.search(raw_target):
        return None
    low = " ".join(raw_target.lower().split())
    for prefix in ("the ", "my ", "a ", "an "):
        if low.startswith(prefix):
            low = low[len(prefix) :].strip()
    if low in ALL_TARGETS:
        return "__all__"
    if low in ACTIVE_TARGETS:
        return "__active__"
    if not low or low in _GENERIC_TARGETS or low.endswith((" tab", " tabs")):
        return None
    # Allow "close all the brave windows" / "close brave windows" while blocking bare "close this window".
    if low.endswith((" windows", " window")):
        stem = re.sub(r"\s+windows?$", "", low).strip()
        for prefix in ("all of the ", "all the ", "every ", "all ", "the ", "my ", "this ", "active ", "current "):
            if stem.startswith(prefix):
                stem = stem[len(prefix) :].strip()
        if not stem or stem in _GENERIC_TARGETS or stem in ("open", "all", "every", "other"):
            return None
        low = stem
    if len(low.split()) > 4:
        return None
    for suffix in (" application", " app", " browser", " desktop"):
        if low.endswith(suffix) and len(low) > len(suffix):
            low = low[: -len(suffix)].strip()
    return low if norm_app(low) else None


def _is_eligible_window(w: TopWindow) -> bool:
    if not w.visible or w.is_tool or w.has_owner:
        return False
    stem = "".join(ch for ch in (w.exe_stem or "").lower().removesuffix(".exe") if ch.isalnum())
    if not stem or stem in BLOCKED_STEMS:
        return False
    return not (stem == "explorer" and w.class_name not in FOLDER_CLASSES)


def list_open_windows(*, enumerator: Callable[[], list[TopWindow]] | None = None, limit: int = 25) -> list[TopWindow]:
    """Return eligible visible user windows (excludes Voxis, protected OS processes, and desktop/taskbar)."""
    enum_fn = enumerator or _enumerate_windows_win32
    return [w for w in enum_fn() if _is_eligible_window(w)][: max(1, limit)]


def select_windows_to_close(query: str, windows: list[TopWindow], *, active_hwnd: int = 0) -> list[TopWindow]:
    """Select only real top-level windows matching `query`, `__active__`, or `__all__`."""
    q_low = (query or "").strip().lower()
    if q_low in ("__all__", "all", "everything") or q_low in ALL_TARGETS:
        return [w for w in windows if _is_eligible_window(w)]
    if q_low in ("__active__", "active") or q_low in ACTIVE_TARGETS:
        eligible = [w for w in windows if _is_eligible_window(w)]
        if not eligible:
            return []
        if active_hwnd:
            return [w for w in eligible if w.hwnd == active_hwnd][:1]
        return [eligible[0]]

    if norm_app(query) in ("browseros", "browserosneo"):
        return [w for w in windows if _is_eligible_window(w) and "browseros neo" in w.title.lower()]

    stems = resolve_target_stems(query)
    if not stems:
        return []
    # Never let a user close blocked OS/self executables via generic matching.
    if all(s in BLOCKED_STEMS for s in stems):
        return []
    matches: list[TopWindow] = []
    for w in windows:
        if not _is_eligible_window(w):
            continue
        stem = "".join(ch for ch in (w.exe_stem or "").lower().removesuffix(".exe") if ch.isalnum())
        if stem in stems:
            matches.append(w)
    if matches:
        return matches
    # Safe prefix fallback only for stems >= 5 chars (e.g. "antigravity" vs "antigravityide"), never short abbreviations.
    for w in windows:
        if not _is_eligible_window(w):
            continue
        stem = "".join(ch for ch in (w.exe_stem or "").lower().removesuffix(".exe") if ch.isalnum())
        if stem != "explorer" and any(len(want) >= 5 and stem.startswith(want) for want in stems):
            matches.append(w)
    return matches


def _enumerate_windows_win32() -> list[TopWindow]:
    if sys.platform != "win32":
        return []
    import ctypes
    from ctypes import wintypes

    user32 = ctypes.windll.user32
    kernel32 = ctypes.windll.kernel32

    def _pid_stem(pid: int) -> str:
        if not pid:
            return ""
        h = kernel32.OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, False, pid)
        if not h:
            return ""
        try:
            buf_len = wintypes.DWORD(1024)
            buf = ctypes.create_unicode_buffer(1024)
            if not kernel32.QueryFullProcessImageNameW(h, 0, buf, ctypes.byref(buf_len)):
                return ""
            path = buf.value
            file_name = path.replace("\\", "/").rsplit("/", 1)[-1]
            return file_name[:-4] if file_name.lower().endswith(".exe") else file_name
        finally:
            kernel32.CloseHandle(h)

    def _class_name(hwnd: int) -> str:
        buf = ctypes.create_unicode_buffer(128)
        n = user32.GetClassNameW(hwnd, buf, 128)
        return buf.value[:n] if n > 0 else ""

    def _window_text(hwnd: int) -> str:
        n = user32.GetWindowTextLengthW(hwnd)
        if n <= 0:
            return ""
        buf = ctypes.create_unicode_buffer(n + 1)
        got = user32.GetWindowTextW(hwnd, buf, n + 1)
        return buf.value[:got] if got > 0 else ""

    def _core_window_pid(frame_hwnd: int, frame_pid: int) -> int:
        found = [frame_pid]
        enum_child_proc = ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)

        def _cb(child: int, _lparam: int) -> bool:
            if _class_name(child) == "Windows.UI.Core.CoreWindow":
                cpid = wintypes.DWORD(0)
                user32.GetWindowThreadProcessId(child, ctypes.byref(cpid))
                if cpid.value and cpid.value != frame_pid:
                    found[0] = cpid.value
                    return False
            return True

        user32.EnumChildWindows(frame_hwnd, enum_child_proc(_cb), 0)
        return found[0]

    out: list[TopWindow] = []
    enum_proc = ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)

    def _on_win(hwnd: int, _lparam: int) -> bool:
        if not user32.IsWindowVisible(hwnd):
            return True
        cls = _class_name(hwnd)
        ex_style = user32.GetWindowLongW(hwnd, GWL_EXSTYLE)
        is_tool = bool((ex_style & WS_EX_TOOLWINDOW) and not (ex_style & WS_EX_APPWINDOW))
        has_owner = bool(user32.GetWindow(hwnd, GW_OWNER))
        pid_val = wintypes.DWORD(0)
        user32.GetWindowThreadProcessId(hwnd, ctypes.byref(pid_val))
        pid = int(pid_val.value)
        if cls == "ApplicationFrameWindow":
            pid = _core_window_pid(hwnd, pid)
        stem = _pid_stem(pid)
        if not stem:
            return True
        out.append(
            TopWindow(
                hwnd=int(hwnd),
                pid=pid,
                exe_stem=stem,
                class_name=cls,
                title=_window_text(hwnd),
                visible=True,
                is_tool=is_tool,
                has_owner=has_owner,
            )
        )
        return True

    user32.EnumWindows(enum_proc(_on_win), 0)
    return out


def _post_close_win32(hwnd: int) -> bool:
    if sys.platform != "win32":
        return False
    import ctypes

    return bool(ctypes.windll.user32.PostMessageW(hwnd, WM_CLOSE, 0, 0))


def close_app_windows(
    name: str,
    *,
    enumerator: Callable[[], list[TopWindow]] | None = None,
    poster: Callable[[int], bool] | None = None,
    active_hwnd: int | None = None,
) -> dict:
    """Gracefully close visible top-level windows belonging to `name`, `active`, or `all` via WM_CLOSE."""
    clean = (name or "").strip()
    low = clean.lower()
    is_special = (
        low in ("__all__", "all", "everything", "__active__", "active") or low in ALL_TARGETS or low in ACTIVE_TARGETS
    )
    if not is_special:
        stems = resolve_target_stems(clean)
        if not stems:
            return {"ok": False, "error": f"invalid app name {clean!r}"}
        if all(s in BLOCKED_STEMS for s in stems):
            return {"ok": False, "error": f"refused to close protected process {clean!r}"}
    if active_hwnd is None and sys.platform == "win32" and (low in ("__active__", "active") or low in ACTIVE_TARGETS):
        import ctypes

        active_hwnd = int(ctypes.windll.user32.GetForegroundWindow() or 0)
    enum_fn = enumerator or _enumerate_windows_win32
    post_fn = poster or _post_close_win32
    targets = select_windows_to_close(clean, enum_fn(), active_hwnd=active_hwnd or 0)
    if not targets:
        return {"ok": False, "error": f"no open window found for {clean!r}"}
    closed: list[str] = []
    for win in targets:
        if post_fn(win.hwnd):
            closed.append(win.title or win.exe_stem)
    if not closed:
        return {"ok": False, "error": f"Windows refused to close {clean!r}"}
    out: dict = {"ok": True, "app": clean, "count": len(closed), "closed": closed[:5]}
    if enumerator is None and sys.platform == "win32":
        import time

        sent_hwnds = {w.hwnd for w in targets}
        deadline = time.monotonic() + 0.20
        remaining = len(sent_hwnds)
        while time.monotonic() < deadline:
            time.sleep(0.02)
            live_hwnds = {w.hwnd for w in enum_fn()}
            remaining = len(sent_hwnds & live_hwnds)
            if remaining == 0:
                break
        out["verified"] = remaining == 0
        if remaining:
            out["remaining"] = remaining
    return out
