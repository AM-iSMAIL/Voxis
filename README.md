<p align="center">
  <img src="clients/windows/assets/voxis-icon-256.png" alt="Voxis logo" width="96" height="96">
</p>

<h1 align="center">Voxis</h1>

<p align="center">
  <b>Open-source voice &amp; screen desktop AI assistant — talk naturally, and Voxis sees your screen, clicks, types, scrolls, and gets it done.</b>
</p>

<p align="center">
  <a href="https://voxis-bay.vercel.app"><img src="https://img.shields.io/badge/Website-voxis--bay.vercel.app-0ea5e9?style=for-the-badge" alt="Live Website"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/License-MIT-3b82f6?style=for-the-badge" alt="License: MIT"></a>
  <img src="https://img.shields.io/badge/Windows-Rust%20%2B%20Direct2D-a855f7?style=for-the-badge" alt="Windows Rust + Direct2D">
  <img src="https://img.shields.io/badge/Brain-Python%203.11%2B-0284c7?style=for-the-badge" alt="Python 3.11+">
</p>

<p align="center">
  <a href="https://voxis-bay.vercel.app"><b>Live Website</b></a> ·
  <a href="#quick-start-windows">Quick Start</a> ·
  <a href="#architecture">Architecture</a> ·
  <a href="#providers--models">Models</a> ·
  <a href="#security--api-key-safety">Security</a> ·
  <a href="#license--attribution">License</a>
</p>

---

## Overview

**Voxis** (`v0.3.0`) pairs a fast, native **Rust + Win32 + Direct2D** desktop client with a loopback-only **Python** brain. Speak hands-free (`Live` mode), use push-to-talk (`Ctrl+Space`), or type commands directly — Voxis captures your screen with per-monitor DPI awareness, picks the right UI target, and executes actions cleanly across your apps.

> **Live Website:** [https://voxis-bay.vercel.app](https://voxis-bay.vercel.app)  
> Static landing page hosted on Vercel — pure HTML/CSS/SVG with zero backend endpoints and zero API keys.

---

## Key Features

- **Native Obsidian UI (`voxis-app.exe`):** Pure-black Direct2D interface with cyan → blue → violet accent gradients, Win11 dark window chrome, vector iconography, compact monospace timings, and live microphone/audio waveform visualizers.
- **Voice & Live Duplex Mode:** Hands-free two-way conversation alongside push-to-talk (`Ctrl+Space`), instant local command matching, and turn-scoped deduplication (`open`, `type`, `alt+f4`, and media toggle guards) to prevent duplicate actions or bounce loops.
- **Accurate Screen & Input Control:**
  - Per-monitor DPI-aware capture (`PER_MONITOR_AWARE_V2`) synced to the brain's 1280px coordinate space.
  - Smooth interpolated mouse drags (volume sliders, scrubbers), double-click, scrolling, typing, and region/element `screenshot` capture saved under `Pictures\Voxis\`.
  - UI Automation (`UIA`) accessibility fallback and foreground-window validation (`Alt+F4` desktop-shell refusal and `Ctrl+W` PID locking).
- **Model-Agnostic Brain:** Bring your own API key for Google Gemini / Gemini Live, OpenAI, Anthropic, NVIDIA, OpenRouter, or run offline with Ollama / scripted `fake:demo`.
- **MCP Integration:** Expose Voxis tools cleanly to coding agents while keeping credentials inside your OS vault.
- **Code-Enforced Safety:** Loopback-only WebSocket transport with HMAC-SHA256 owner-token verification, secret redaction in reports/logs/memory, URL/shell validation, and `Esc` twice emergency stop.

---

## Architecture

| Component | Path | Responsibility |
| --- | --- | --- |
| Windows Desktop App | `clients/windows/` | Native Win32/Direct2D UI (`voxis-app.exe`), CLI runner (`voxis-windows.exe`), WGC capture, WinHTTP probes, Windows Credential Manager, audio I/O |
| Shared Client Core | `clients/core/` | WebSocket transport, session state machine, consent/disclosure, HMAC owner proof, safety & privacy filters |
| Wire Protocol | `clients/protocol/`, `protocol/` | `voxis-protocol.v1.json` envelope and event schemas shared between clients and brain |
| Rust Safety & Grammar | `clients/brain/` | `voxis-pycompat`, `voxis-lines`, and `voxis-gate` parity crates matching Python safety rules verdict-for-verdict |
| Python Brain | `src/voxis/` | Server (`voxis.cli serve`), planner & Live agents, visual grounder, STT, instant command fast-path, provider adapters |
| Static Website | `docs/` | Pure static HTML/CSS/assets landing page deployed at [voxis-bay.vercel.app](https://voxis-bay.vercel.app) |
| macOS / Linux Previews | `app/`, `clients/linux/` | Swift macOS client and Rust X11/Wayland Linux client |

---

## Providers & Models

Voxis reads API keys from your OS credential vault (**Windows Credential Manager** under `ai.voxis.app/*`, or macOS Keychain) or from environment variables at runtime — never from committed files:

| Provider | Env Var / Vault Key | Notes |
| --- | --- | --- |
| Google Gemini / Live | `GEMINI_API_KEY` | Planner, grounding, STT, and low-latency Live duplex audio |
| OpenAI | `OPENAI_API_KEY` | Planner & transcription |
| Anthropic | `ANTHROPIC_API_KEY` | Planner |
| NVIDIA | `NVIDIA_API_KEY` | OpenAI-compatible NIM endpoint |
| OpenRouter | `OPENROUTER_API_KEY` | Access to multi-vendor models via one key |
| DeepSeek / AI Gateway | `DEEPSEEK_API_KEY`, `AI_GATEWAY_API_KEY` | Optional provider adapters |
| Ollama / Local | *(none required)* | Localhost inference; zero screenshots sent to unselected clouds |
| Demo (`fake:demo`) | *(none required)* | Scripted offline demo for testing |

---

## Quick Start (Windows)

### Prerequisites
- **Python 3.11+** (or [uv](https://docs.astral.sh/uv/))
- **Rust 1.85+** (MSVC toolchain or `xwin` SDK libraries for static CRT builds)

### 1. Clone & install Python brain
```powershell
git clone https://github.com/AM-iSMAIL/Voxis.git
cd Voxis
python -m venv .venv
.\.venv\Scripts\Activate.ps1
pip install -e ".[voice,dev]"
```

### 2. Run the offline demo (no API key needed)
Open two terminals:
```powershell
# Terminal 1 — brain
python -m voxis.cli serve --provider fake:demo --decider local

# Terminal 2 — simulated client
cargo run --manifest-path clients/Cargo.toml -p voxis-windows --bin voxis-windows -- --fake --mode dry-run --text "hi"
```

### 3. Build the Windows desktop app
```powershell
cargo build --manifest-path clients/Cargo.toml --release --locked -p voxis-windows --bin voxis-app --bin voxis-windows
```
Run `clients\target\release\voxis-app.exe` and configure your provider key in **Settings** (stored securely in Windows Credential Manager).

### 4. Run tests & checks
```powershell
# Python tests
pytest -q

# Rust workspace tests & lint
cargo test --manifest-path clients/Cargo.toml --workspace --locked
cargo clippy --manifest-path clients/Cargo.toml --workspace --all-targets --locked -- -D warnings
```

---

## Security & API Key Safety

- **No hardcoded keys anywhere:** API keys are entered in the app UI (stored in **Windows Credential Manager** under `ai.voxis.app/*`) or passed via local `.env` / shell environment variables.
- **Strict `.gitignore`:** `.env`, `.env.*`, `*.log`, `*.pfx`, `*.pem`, `*.key`, `.vercel/`, `runs/`, `.scratch/`, `clients/target/`, `clients/windows/packaging/out/`, and local runtime JSON files (`settings.json`, `history.json`, `memory.json`, `readiness.json`, `client-consent.json`, `acting.lock`) are ignored and never committed.
- **Do not commit secrets:** Copy [`.env.example`](.env.example) to `.env` only for local CLI use.
- **Loopback-only brain:** Listens on `ws://127.0.0.1:8765/v1/session` and verifies each launcher with a fresh 32-byte HMAC-SHA256 owner token (`VOXIS_OWNER_TOKEN`).
- **Local kill switch:** Press **`Esc` twice** within 1 second to stop an active task immediately.
- **No telemetry:** Screenshots, audio, and accessibility text are sent only to the provider you explicitly enable.

---

## Other Platforms

- **macOS (preview):** Source under `app/` (`Swift`, macOS 14+ Apple Silicon).
- **Linux (preview):** Source under `clients/linux/` (`X11` / `Wayland`).

See [SECURITY.md](SECURITY.md), [CONTRIBUTING.md](CONTRIBUTING.md), [PRODUCTION_READINESS.md](PRODUCTION_READINESS.md), and [BENCHMARKS.md](BENCHMARKS.md) for engineering details.

---

## License & Attribution

Released under the **MIT License** — see [LICENSE](LICENSE).

- Copyright (c) 2026 **AM-iSMAIL** (Voxis modifications, Windows desktop redesign, branding, Live/grounding/safety updates)
- Copyright (c) 2026 **Freefall contributors** — Voxis is based on the MIT-licensed upstream project [walidboulanouar/freefall](https://github.com/walidboulanouar/freefall).
