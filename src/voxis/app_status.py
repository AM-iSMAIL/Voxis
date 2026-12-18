"""What Voxis.app itself is missing, for `voxis doctor`.

`voxis doctor` runs in a terminal, and macOS gives that terminal its own
permissions. After an install done by an AI agent, the grants often end up
on the terminal while Voxis.app has none, and the app "does not take
input". The app records its own grants in
~/Library/Application Support/Voxis/readiness.json (written by
VoxisCore/InputReadiness.swift at launch and on each request: no keys, no
request text). This module reads that file and words the fixes for the app,
not for the terminal.
"""

from __future__ import annotations

import json
import os
import sys
import time
from datetime import datetime
from pathlib import Path

STATUS_FILE = Path("Library/Application Support/Voxis/readiness.json")
WINDOWS_STATUS_FILE = Path("AppData/Local/Voxis/readiness.json")
APP_PLACES = (
    (
        Path(os.environ.get("ProgramFiles") or r"C:\Program Files") / "Voxis",
        Path("AppData/Local/Programs/Voxis"),
    )
    if sys.platform == "win32"
    else (Path("/Applications/Voxis.app"), Path("Applications/Voxis.app"))
)
SETTINGS = "System Settings > Privacy & Security"


def status_path(home: Path | None = None) -> Path:
    if sys.platform == "win32":
        if home is None and os.environ.get("LOCALAPPDATA"):
            return Path(os.environ["LOCALAPPDATA"]) / "Voxis/readiness.json"
        return (home or Path.home()) / WINDOWS_STATUS_FILE
    return (home or Path.home()) / STATUS_FILE


def installed_app(home: Path | None = None) -> Path | None:
    """Voxis install folder / bundle in standard locations, else None."""
    resolved_home = home or Path.home()
    places = list(APP_PLACES)
    if sys.platform == "win32" and home is None and os.environ.get("LOCALAPPDATA"):
        places.append(Path(os.environ["LOCALAPPDATA"]) / "Programs/Voxis")
    for place in places:
        path = place if place.is_absolute() else resolved_home / place
        if path.is_dir():
            return path
    return None


def read_status(path: Path) -> dict | None:
    """The app's last check, or None when missing or not readable as one."""
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return None
    if not isinstance(data, dict) or data.get("version") != 1:
        return None
    needed = {"checked_at": str, "screen_recording": bool, "accessibility": bool, "microphone": str}
    if any(not isinstance(data.get(k), t) for k, t in needed.items()):
        return None
    return data


def _age(checked_at: str, now: float) -> str:
    try:
        then = datetime.fromisoformat(checked_at.replace("Z", "+00:00")).timestamp()
    except ValueError:
        return "at an unknown time"
    s = max(0, int(now - then))
    if s < 90:
        return "just now"
    if s < 90 * 60:
        return f"{round(s / 60)} min ago"
    if s < 36 * 3600:
        return f"{round(s / 3600)} h ago"
    return f"{round(s / 86400)} days ago"


MIC_WORDS = {
    "allowed": "ok",
    "not-asked": "not asked yet (asked when you first hold the talk key)",
    "denied": "DENIED",
    "restricted": "restricted",
}


def report(status: dict | None, app: Path | None, now: float | None = None) -> tuple[list[str], list[str]]:
    """(lines to print, fixes) for Voxis.app's own permissions."""
    now = time.time() if now is None else now
    if status is None:
        if app is None:
            if sys.platform == "win32":
                return ["Voxis: not found in Program Files or LocalAppData\\Programs (CLI only)."], []
            return ["Voxis.app: not found in /Applications or ~/Applications (CLI only)."], []
        if app.suffix == ".app" or sys.platform != "win32":
            return [f"Voxis.app at {app}: no check recorded yet."], [
                "Open Voxis.app once (open -a Voxis) so it records its own permissions, then run voxis doctor again. "
                "The permissions listed at the top belong to this terminal, not to Voxis.app."
            ]
        return [f"Voxis at {app}: no check recorded yet."], [
            "Open Voxis once so it records its own readiness, then run voxis doctor again."
        ]
    where = status.get("app_path") or (str(app) if app else ("Voxis" if sys.platform == "win32" else "Voxis.app"))
    is_win_app = sys.platform == "win32" and not str(where).endswith(".app") and (app is None or app.suffix != ".app")
    if is_win_app:
        lines = [f"Voxis for Windows's own readiness (recorded by the app {_age(status['checked_at'], now)}, {where}):"]
        lines.append(f"  {'Screen Capture':<17} {'ok' if status['screen_recording'] else 'MISSING'}")
        lines.append(f"  {'UI Automation':<17} {'ok' if status['accessibility'] else 'MISSING'}")
        lines.append(f"  {'Microphone':<17} {MIC_WORDS.get(status['microphone'], status['microphone'])}")
        talk = status.get("talk_shortcut_problem")
        lines.append(f"  {'Talk shortcut':<17} {'ok' if not talk else 'NOT WORKING: ' + str(talk)}")

        fixes = []
        if not status["screen_recording"]:
            fixes.append(
                "Voxis cannot capture the screen via Windows Graphics Capture. Ensure you are in an interactive "
                "desktop session (not headless or locked) and re-run voxis-app."
            )
        if not status["accessibility"]:
            fixes.append(
                "Voxis cannot access UI Automation controls. Restart Voxis cleanly, and run elevated if automating "
                "Administrator windows."
            )
        if status["microphone"] == "denied":
            fixes.append(
                "Voxis cannot hear you: microphone access is off. Open Windows Settings > Privacy & security > "
                "Microphone and enable desktop app access, or type your request instead."
            )
        if talk:
            fixes.append(
                f"Voxis's talk shortcut does not work: {talk} Pick another in Voxis > Settings > Shortcuts."
            )
        return lines, fixes

    lines = [f"Voxis.app's own permissions (recorded by the app {_age(status['checked_at'], now)}, {where}):"]
    lines.append(f"  {'Screen Recording':<17} {'ok' if status['screen_recording'] else 'MISSING'}")
    lines.append(f"  {'Accessibility':<17} {'ok' if status['accessibility'] else 'MISSING'}")
    lines.append(f"  {'Microphone':<17} {MIC_WORDS.get(status['microphone'], status['microphone'])}")
    talk = status.get("talk_shortcut_problem")
    lines.append(f"  {'Talk shortcut':<17} {'ok' if not talk else 'NOT WORKING: ' + str(talk)}")

    fixes = []
    tail = "turn on Voxis (not this terminal), then quit and reopen Voxis."
    if not status["screen_recording"]:
        fixes.append(
            "Voxis.app cannot see the screen: Screen Recording is off for Voxis. Open "
            f"{SETTINGS} > Screen & System Audio Recording, {tail}"
        )
    if not status["accessibility"]:
        fixes.append(
            "Voxis.app cannot read or use other apps, so no screen is sent and nothing is clicked or typed: "
            f"Accessibility is off for Voxis. Open {SETTINGS} > Accessibility (on macOS 27.3 and later: System & "
            f"App Protection Override), {tail} Already on? Remove Voxis with - and add this copy with +."
        )
    if status["microphone"] == "denied":
        fixes.append(
            f"Voxis.app cannot hear you: the microphone is off for Voxis. Open {SETTINGS} > Microphone and "
            "turn on Voxis, or type your request instead."
        )
    if talk:
        fixes.append(
            f"Voxis.app's talk shortcut does not work: {talk} Pick another in Voxis > Settings > Shortcuts."
        )
    return lines, fixes


def check(home: Path | None = None, now: float | None = None) -> tuple[list[str], list[str], bool]:
    """(lines, fixes, the app is installed or has recorded a check)."""
    app = installed_app(home)
    status = read_status(status_path(home))
    lines, fixes = report(status, app, now)
    return lines, fixes, app is not None or status is not None
