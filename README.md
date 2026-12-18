<p align="center">
  <img src="clients/windows/assets/voxis-icon-256.png" alt="Voxis" width="96" height="96">
</p>

<h1 align="center">Voxis</h1>

<p align="center"><b>Talk, it clicks. Open-source voice &amp; screen computer-use agent for Windows, macOS &amp; Linux.</b></p>

<p align="center">
  <a href="https://voxis-bay.vercel.app"><img src="https://img.shields.io/badge/Website-voxis--bay.vercel.app-22d3ee?style=flat-square" alt="Website"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-3b82f6?style=flat-square" alt="License: MIT"></a>
  <img src="https://img.shields.io/badge/Windows-Rust%20%2B%20Direct2D-a855f7?style=flat-square" alt="Windows Rust and Direct2D">
  <img src="https://img.shields.io/badge/Python-3.11%2B-0284c7?style=flat-square" alt="Python 3.11+">
  <img src="https://img.shields.io/badge/MCP-ready-0f172a?style=flat-square" alt="MCP Ready">
</p>

<p align="center">
  <a href="https://voxis-bay.vercel.app">Website</a> ·
  <a href="#install">Install</a> ·
  <a href="#how-it-works">How it works</a> ·
  <a href="#features">Features</a> ·
  <a href="#use-it-from-other-agents-mcp">MCP</a> ·
  <a href="#use-any-model">Models</a> ·
  <a href="#command-grammar">Commands</a> ·
  <a href="#safety">Safety</a>
</p>

Voxis is an open-source voice and screen agent that works with any model: Google Gemini / Gemini Live, OpenAI, Anthropic, NVIDIA, OpenRouter, or a local model running on your machine through Ollama, LM Studio, or vLLM. It streams your screen and your voice, runs commands the moment each line is written, and hands quick judgments to a fast decision model so the big model only plans.

## Install

### Windows (primary native client)

Requires **Python 3.11+** (or [uv](https://docs.astral.sh/uv/)) and **Rust 1.85+** (MSVC toolchain or `xwin` SDK libraries for static CRT builds).

```powershell
git clone https://github.com/AM-iSMAIL/Voxis.git
cd Voxis
python -m venv .venv
.\.venv\Scripts\Activate.ps1
pip install -e ".[voice,dev]"
```

Build the native Windows desktop app (`voxis-app.exe`) and CLI client (`voxis-windows.exe`):

```powershell
cargo build --manifest-path clients/Cargo.toml --release --locked -p voxis-windows --bin voxis-app --bin voxis-windows
.\clients\target\release\voxis-app.exe
```

On first launch, Voxis starts its own local brain, asks you to pick a model, and saves your API key in **Windows Credential Manager** under `ai.voxis.app/*`.

**Try offline without an API key** (two terminals):

```powershell
# Terminal 1 — local brain with scripted demo model
python -m voxis.cli serve --provider fake:demo --decider local

# Terminal 2 — simulated dry-run client (posts no real input)
cargo run --manifest-path clients/Cargo.toml -p voxis-windows --bin voxis-windows -- --fake --mode dry-run --text "hi"
```

### macOS & Linux (previews)

- **macOS (`app/`):** Swift menu-bar app for macOS 14+ on Apple Silicon (build with Command Line Tools, no Xcode needed: `make app`).
- **Linux (`clients/linux/`):** Rust X11 / Wayland client preview.

## How it works

```mermaid
flowchart LR
    S["Screen stream (change-gated, DPI-aware)"] --> P
    V["Voice (Live duplex / Ctrl+Space)"] --> D
    D{"Decision model (for me? done? risky?)"} --> P
    P["Planner model (one command per line)"] -->|"each line as written"| G
    D --> G
    G["Safety gate (Python + Rust parity)"] --> E["Executor (mouse, keyboard, UIA)"]
    E --> M["Your PC"]
    M -->|"fresh frames"| S
    U["You: Esc twice, mouse or keyboard"] -.->|"stop or pause"| E
```

The desktop client connects strictly to a loopback brain (`ws://127.0.0.1:8765/v1/session`) authenticated with a fresh per-launch 32-byte HMAC-SHA256 owner token (`VOXIS_OWNER_TOKEN`).

## Features

- **Native Windows app (`voxis-app.exe`).** Pure-black Direct2D UI with cyan → blue → violet accents, Win11 dark window chrome, vector iconography, compact monospace timings, and live microphone/voice waveform visualizers reacting to real audio RMS.
- **Any model.** One `vendor:model` string picks the planner: Gemini, Gemini Live, OpenAI, Anthropic, NVIDIA NIM, OpenRouter, DeepSeek, Ollama, LM Studio, vLLM, or any OpenAI-compatible endpoint. No heavy vendor SDKs.
- **Voice in (Live duplex & Push-to-Talk).** Stream continuously in Live mode or hold `Ctrl+Space` for push-to-talk. Common commands skip the model completely through the instant command fast-path.
- **Accurate screen & input control.** Per-monitor DPI-aware capture (`PER_MONITOR_AWARE_V2`) synced to the brain's 1280px coordinate limit, smooth interpolated dragging (for sliders like video volume), double-click, scrolling, typing, region/element `screenshot` capture (`Pictures\Voxis\`), and UI Automation fallback.
- **Turn-scoped deduplication & window guards.** Guards against duplicate app launches (`open`), repeated typing (`type`), accidental `Alt+F4` on desktop shell classes (`Progman`/`WorkerW`/`Shell_TrayWnd`), `Ctrl+W` spilling across apps after a browser closes, and media play/pause bounce loops.
- **Model auto-detection & failover.** Probes available models for your configured key and automatically cools down and fails over across transient `429` / `503` / `404` / timeout responses.
- **Voice that stays on your PC.** `--stt whisper-local` or on-device ONNX models (`parakeet:v3`, `canary:180m-flash`, `whisper:small`, `whisper:turbo`) transcribe locally over loopback with no cloud audio upload.
- **MCP server.** `voxis mcp` lets Claude Code, Codex, and Cursor observe the screen, start tasks, and send commands through the same safety gate.
- **Six clocks & benchmarks.** Every run logs observation, transport, inference, dispatch, app response, and feedback timing locally under `runs/`. See [BENCHMARKS.md](BENCHMARKS.md).

## Four modes

| Mode | What it does | Your pointer | When you touch mouse/keyboard |
| --- | --- | --- | --- |
| **Dry-run** | Plans input and shows where it would act. Posts nothing. | Untouched | Current command stops |
| **Background** | Acts inside the target app through Accessibility / UI Automation where supported. | Never moves | Keep working in other apps |
| **Drive** | Uses the real mouse and keyboard like a person. | Moves | You take over immediately |
| **Guide** | Explains and highlights on screen. Never clicks or types. | Never moves | Keep working normally |

In every mode, **Esc twice** within one second stops everything and releases held keys and buttons.

## Command line

```powershell
python -m voxis.cli doctor                       # Check environment, keys (names only) & providers
python -m voxis.cli doctor --ping                # Test provider access (sends a short request)
python -m voxis.cli models                       # List public models for a provider (no key sent)
python -m voxis.cli serve --provider fake:demo --decider local
python -m voxis.cli run --dry-run --text "search for Voxis"
python -m voxis.cli notes add Mail "Sign emails with Best, Sam"
python -m voxis.cli notes list                   # Show per-app notes
python -m voxis.cli speech-model install parakeet:v3
python -m voxis.cli replay runs/                 # Print timing table of a recorded run
python -m voxis.cli bench --help                 # Measure capture and provider latency
```

## Use it from other agents (MCP)

`voxis mcp` serves MCP over stdio. For HTTP, set `VOXIS_MCP_TOKEN` to a random secret, start `voxis mcp --http 127.0.0.1:8766`, and send `Authorization: Bearer <token>` to `http://127.0.0.1:8766/mcp`.

Claude Code:

```bash
claude mcp add voxis -- voxis mcp
```

Codex (`~/.codex/config.toml`):

```toml
[mcp_servers.voxis]
command = "voxis"
args = ["mcp"]
```

Cursor (`.cursor/mcp.json`):

```json
{ "mcpServers": { "voxis": { "command": "voxis", "args": ["mcp"] } } }
```

| Tool | What it does |
| --- | --- |
| `voxis_observe` | Latest screen frame plus label, mode and tasks |
| `voxis_run_task` | Start a task (`text`, `mode`, optional `provider` and `decider`) |
| `voxis_task_status`, `voxis_tasks` | Follow one task or list them |
| `voxis_act` | Send command lines, validated through the safety gate |
| `voxis_decide` | Ask the decision model typed questions about the current frame |
| `voxis_point` | Hand one pointer step to the optional pointer lane |
| `voxis_stop` | Stop the planner and cancel pending commands |
| `voxis_set_mode` | Switch between `dry-run`, `background`, `drive` and `guide` while idle |

## Use any model

| Provider string | Uses |
| --- | --- |
| `gemini:<model>` | Google Gemini, streamed |
| `gemini-live:<model>` | Gemini Live API (streaming audio and frames in one session) |
| `gemini-computer-use:<model>` | Gemini Computer Use, actions converted to commands |
| `openai:<model>` | OpenAI Responses API, streamed |
| `openai-realtime:<model>` | OpenAI Realtime over WebSocket |
| `anthropic:<model>` | Anthropic Messages API, streamed |
| `nvidia:<model>` | NVIDIA NIM OpenAI-compatible endpoint |
| `openrouter:<model id>` | Any model on OpenRouter (one key, many vendors) |
| `deepseek:<model>` | DeepSeek Chat Completions |
| `ollama:<model>`, `lmstudio:<model>`, `vllm:<model>`, `openai-compatible:<model>` | Local or self-hosted servers |
| `chatgpt:` or `chatgpt:<model>` | Signed-in Codex CLI (`codex login`), no API key required |

Decision models (`--decider`): `openai:gpt-6-luna`, `structured:<provider>`, `jev`, `jev:openrouter:typesafe/jev-1.14`, `nemotron`, or `local` (offline heuristics).

Keys are read at runtime from **Windows Credential Manager** (`ai.voxis.app/*`), macOS Keychain, or environment variables (`GEMINI_API_KEY`, `OPENAI_API_KEY`, `ANTHROPIC_API_KEY`, `NVIDIA_API_KEY`, `OPENROUTER_API_KEY`, `DEEPSEEK_API_KEY`, `AI_GATEWAY_API_KEY`). Copy [`.env.example`](.env.example) to `.env` for local CLI use only — never commit secrets.

## Command grammar

```text
move X Y            click X Y [left|right|middle] [xN]     double X Y
drag X1 Y1 X2 Y2    scroll X Y DX DY                       type "text"
press KEY[+KEY]     hold KEY | release KEY                 wait MS
hold mouse [left|right|middle] | release mouse
inspect X Y W H     say "short spoken reply"               done "summary"
task add "..." | task activate ID | task done ID | note "..."
point "Click the \"Apply\" button"   (pointer lane, when configured)
press #N            type #N "text"      focus #N           (accessibility element N)
open "Notepad"      open "https://example.com"             (app, folder or URL)
point X Y ["label"] | circle X Y R | arrow X1 Y1 X2 Y2 | highlight X Y W H | clear
```

Common requests (`scroll up/down`, `next tab`, `previous tab`, `zoom in/out`, `press ...`, `click`, `double click`, `right click`, `type ...`, `open ...`, `again`, `a little more`) match locally in about a millisecond with no model call and run through the same safety gate.

## What leaves your computer

| What | Whole screen (default) | Private mode (one app) |
| --- | --- | --- |
| **Screen frames** | Every window on the selected display | That app's windows only (rest masked) |
| **Voice** | While holding `Ctrl+Space`, or while Live is on | Same |
| **Accessibility text** | Active app (never password fields) | Target app only (never password fields) |

Everything goes straight to the provider you explicitly select. Use a local Ollama model (and local STT) to keep everything on your machine. There is no telemetry and no backend proxy.

## Safety

- **No hardcoded keys & strict `.gitignore`.** `.env`, `.env.*`, `*.log`, `*.pfx`, `*.pem`, `*.key`, `.vercel/`, `runs/`, `.scratch/`, `clients/target/`, `clients/windows/packaging/out/`, and local runtime JSON files (`settings.json`, `history.json`, `memory.json`, `readiness.json`, `client-consent.json`, `acting.lock`) are never committed.
- **Loopback authentication.** Local WebSocket sessions require a per-launch HMAC-SHA256 owner proof (`VOXIS_OWNER_TOKEN`).
- **Deterministic safety gate.** Cross-language Rust/Python parity crates (`clients/brain/gate`, `clients/brain/lines`) validate commands and shell/URL inputs before execution.
- **Esc twice stops everything.** Releases held keys and buttons immediately.
- **Passwords stay out.** Password and secure field values are never read or sent.
- **Local MCP.** HTTP MCP binds to `127.0.0.1` and requires a bearer token.

Report security issues privately; see [SECURITY.md](SECURITY.md) and [PRODUCTION_READINESS.md](PRODUCTION_READINESS.md).

## Tests

```powershell
# Python suite (offline, no API key needed)
pytest -q

# Rust workspace tests (includes gate & lines parity) and strict Clippy
cargo test --manifest-path clients/Cargo.toml --workspace --locked
cargo clippy --manifest-path clients/Cargo.toml --workspace --all-targets --locked -- -D warnings
```

## Contributing

Pull requests and issues are welcome. See [CONTRIBUTING.md](CONTRIBUTING.md) and open issues at [AM-iSMAIL/Voxis/issues](https://github.com/AM-iSMAIL/Voxis/issues).

## License & Attribution

MIT License — see [LICENSE](LICENSE).

- Copyright (c) 2026 **AM-iSMAIL** (Voxis modifications, Windows Direct2D redesign, Live voice & grounding fixes, safety hardening, branding)
- Copyright (c) 2026 **Freefall contributors** — Voxis is based on the MIT-licensed upstream project [walidboulanouar/freefall](https://github.com/walidboulanouar/freefall).

The optional pointer lane talks to [Dexter-1 0.8B](https://huggingface.co/SteelmanLabs/Dexter-1-0.8B) by Steelman Labs (Apache 2.0). Neither is bundled; you run the server yourself.
