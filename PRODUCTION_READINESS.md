# Freefall Production Readiness Engineering Report

*(Updated incrementally as each phase is verified. All reported test counts reflect actual commands executed after the latest edits for that phase.)*

---

## Phase 1 — Critical Security Fixes

### Identified Vulnerabilities & Root Causes
1. **Default Gemini visual grounder bypassed `--only-named-hosted`:** `Config.grounder` defaulted to `"gemini:gemini-3-flash-preview"`, while `keep_unnamed_local()` cleared only `decider` and `stt`, and `cmd_serve()` did not record `cfg.only_named_hosted = True` when `--only-named-hosted` was passed.
2. **`_live_grounder` leaked screenshots to Gemini:** Even on local Ollama sessions or OpenAI + `openai-realtime` sessions, `cfg.live_provider`'s default (`"gemini-live:gemini-4-live"`) and `Config.grounder` allowed `_live_grounder(cfg)` to select Gemini when `GEMINI_API_KEY` was in the environment.
3. **Unconditional key forwarding via `brain_key_accounts`:** `clients/windows/src/ui/store.rs::brain_key_accounts()` unconditionally appended `GEMINI_API_KEY`, `OPENAI_API_KEY`, `DEEPGRAM_API_KEY`, and `GROQ_API_KEY`, leaking all saved Credential Manager keys into every brain subprocess (including `Local` Ollama and `OpenAI` sessions), and disabling `--decider local` whenever `OPENAI_API_KEY` happened to be saved.
4. **Cloud STT fallback on `voice_local` / `Local` / `Demo`:** `resolve_stt_spec()` picked Groq/Deepgram/OpenAI/Gemini cloud STT whenever `speech_model` was empty, ignoring `settings.voice_local` and `Local`/`Demo` providers.
5. **Incomplete Disclosure & `SetLive` consent ordering:** `Disclosure::recipients()` did not account for active cloud grounders (`grounder`) or non-OpenAI cloud STTs (`Deepgram`, `Groq`, `Google`), and `SetLive(true)` checked `disclosure_accepted()` before `m.live` or a pending Live flag was active, so `Google` (Live provider) could be omitted from consent and the running brain was not restarted with `--grounder` / Live keys when Live was toggled on.

### Files Modified
- `src/freefall/config.py`: Added internal `only_named_hosted: bool` field (`INTERNAL_FIELDS`).
- `src/freefall/safety/egress.py`: Cleared unnamed non-local `cfg.grounder` in `keep_unnamed_local()`.
- `src/freefall/cli.py`: Added `--grounder` CLI flag to `serve`, wired into `_config_from_args()`, and set `cfg.only_named_hosted = True` in `cmd_serve()`.
- `src/freefall/server/session.py`: Restricted `_live_grounder(cfg, live_spec=...)` so unnamed non-local grounders never activate for local planners or `--only-named-hosted`, and non-Gemini sessions fall back only to their selected planner/live provider.
- `clients/windows/src/ui/store.rs`: Scoped `brain_key_accounts()`, added `spec_key_account()`, `selected_stt_and_account()`, `brain_keys_for_settings()`, tightened `resolve_stt_spec()`, added `Disclosure::spec_recipient()` + `Deepgram`, and updated `Disclosure::recipients()` + unit tests.
- `clients/windows/src/ui/model.rs`: Added `pending_disclosure_live`, `active_cloud_grounder()`, `active_cloud_stt()`, `openai_tts_active()`, updated `voice_stays_local()`, `live_provider_active()`, `recipients()`, and added unit test `phase1_model_recipients_include_active_cloud_services_without_leaking`.
- `clients/windows/src/ui/app_runtime.rs`: Added `build_brain_command_with_grounder()` passing `--grounder` only when explicitly selected, tracked `BrainSig` / `last_brain_sig`, gated `SetLive(true)` via `pending_disclosure_live`, reconnected cleanly when keys/grounder/STT/voice settings change on `SetLive`, `SaveSettings`, `SelectSpeechModel`, and `DeleteKey`.
- `tests/test_hosted_services_disclosed_1250.py` & `tests/test_live_agent_refs.py`: Added regression tests for `--only-named-hosted`, explicit `--grounder`, local Ollama isolation, and non-Gemini OpenAI isolation.

### Verification Executed (Phase 1)
- Python tests: `.venv\Scripts\python.exe -m pytest -q tests/test_hosted_services_disclosed_1250.py tests/test_local_planner_keeps_jobs_local_1220.py tests/test_live_agent_refs.py tests/test_session_windows_voice.py tests/test_providers.py tests/test_live.py tests/test_serve_args.py tests/test_owner_token.py` -> **195 passed**.
- Rust tests:
  - `cargo test -p freefall-windows` -> **150 unit tests + 2 integration tests + 1 test + 5 tests passed** (0 failed).
  - `cargo test -p freefall-client-core` -> **31 unit tests + 5 spec tests passed** (0 failed).
  - `cargo test -p freefall-protocol` -> **3 unit tests + 5 spec tests passed** (0 failed).
- Clippy: `cargo clippy -p freefall-windows -p freefall-client-core --all-targets -- -D warnings` -> **passed with 0 warnings/errors**.
- Formatting: `rustfmt --edition 2024 --check` on `clients/windows/src/ui/model.rs` -> clean (`store.rs` and `app_runtime.rs` contain pre-existing formatting differences outside Phase 1 edits).

---

## Phase 2 — Windows Execution Safety

### Identified Vulnerabilities & Root Causes
1. **Window-yield race condition between worker thread and UI thread:** `Client::handle(BrainEvent::Commands)` in `clients/core/src/session.rs` immediately invoked `self.run_queue()?` on the background session worker thread before `app_runtime.rs`'s UI thread received `BgMsg::BrainEvent(BrainEvent::Commands)` and called `yield_main_window_for_action()`. Consequently, Drive and Live `click`/`type`/`key` inputs could execute against Freefall's own visible/focused window.
2. **Focus & self-target gap in FullScreen Drive mode:** `win/input.rs` checked target window ownership only in Private mode (`target.is_some()`), allowing accidental FullScreen clicks/keystrokes on Freefall's own UI/overlay windows if focus lagged or coordinates overlapped Freefall. Additionally, `yield_main_window_for_action` only waited a blind 30ms when restoring `last_external_hwnd` and did not check foreground non-command Freefall dialogs (`win_settings`, `win_history`, `win_disclosure`).

### Files Modified
- `clients/core/src/session.rs`: Added `set_yield_gate()`, `pending_yield_seq()`, `acknowledge_yield()`, `command_needs_yield()`, and `awaiting_yield` / `yield_seq` tracking to gate `run_queue()` until UI yield acknowledgment for desktop-input commands in Drive or active Live sessions.
- `clients/windows/src/ui/app_runtime.rs`: Enabled `client.set_yield_gate(true)` in `connect_session()`, added `BgMsg::YieldForCommands { seq, has_open }` and `SessionReq::YieldAck { seq }`, minimized any foreground Freefall dialogs in `yield_main_window_for_action()`, and polled until foreground leaves Freefall before acknowledging.
- `clients/windows/src/win/input.rs`: Guarded FullScreen Drive input and `TypingWatch` against targeting Freefall's own process HWNDs (`pid == std::process::id()`).
- `clients/core/tests/session_fake.rs` & `clients/windows/src/keys.rs`: Added regression tests for Drive/Live command yield-ordering, stale yield ACK rejection, multi-batch FIFO ordering, and self-window refusal.

### Verification Executed (Phase 2)
- `cargo test -p freefall-client-core` -> **70 unit + 10 `brain_e2e` + 32 `session_fake` + 5 `spec` tests passed** (0 failed).
- `cargo test -p freefall-windows` -> **151 unit + 2 integration + 1 binary + 5 fixture tests passed** (0 failed).
- `cargo clippy -p freefall-client-core -p freefall-windows --all-targets -- -D warnings` -> **passed with 0 warnings/errors**.
- `rustfmt --edition 2024 --check` on `clients/windows/src/keys.rs` & `clients/windows/src/win/input.rs` -> clean.

---

## Phase 3 — Network and API Reliability

### Identified Vulnerabilities & Root Causes
1. **Unbounded WinHTTP timeouts & duplicated request code:** `check_api_key_http` duplicated all WinHTTP handle/request logic from `winhttp_request_with_body` and omitted `WinHttpSetTimeouts` completely, risking multi-minute hangs on stalled sockets. `winhttp_request_with_body` also accepted `timeout_ms <= 0` (which WinHTTP treats as infinite) and ignored failures from `WinHttpAddRequestHeaders` and `WinHttpSetTimeouts`. `win/speech.rs::stream_openai_tts` similarly omitted `WinHttpSetTimeouts`.
2. **CRLF / header injection in API keys:** Neither `check_api_key_http`, `probe_provider_models_http`, `winhttp_request_with_body`, nor `stream_openai_tts` rejected internal `\r`/`\n`/NUL characters or malformed HTTP headers.
3. **Slow Gemini auto-detection:** `pick_verified_gemini_model()` probed up to 14 sequential `:generateContent` requests (`up to ~34s`).

### Files Modified
- `clients/windows/src/ui/store.rs`: Added `sanitize_api_key()`, `validate_http_headers()`, `bounded_winhttp_timeout_ms()` (`500..=15_000 ms`), unified `winhttp_request_inner()`, deduplicated `check_api_key_http()` and `winhttp_request_with_body()`, rejected CR/LF/NUL keys with `KeyVerdict::Refused` / explicit errors, reduced `GEMINI_PROBE_MAX_CANDIDATES` from 14 to 3, and added regression tests.
- `clients/windows/src/win/speech.rs`: Validated `sanitize_api_key(api_key)` and set bounded `WinHttpSetTimeouts` in `stream_openai_tts()`.

### Verification Executed (Phase 3)
- `cargo test -p freefall-windows` -> **152 unit + 2 integration + 1 binary + 5 fixture tests passed** (0 failed).
- `cargo clippy -p freefall-windows --all-targets -- -D warnings` -> **passed with 0 warnings/errors**.

---

## Phase 4 — Memory and Long-Session Reliability

### Identified Issues & Root Causes
1. **Unbounded session event vectors:** `Client` (`clients/core/src/session.rs`) stored `log`, `said`, `labels`, `results`, `live_transcripts`, `safety_events`, `clock_reports`, `errors`, and `refusals` in unbounded `Vec`s. Long multi-hour GUI sessions never drained consumed per-event buffers (`said`, `labels`, `live_transcripts`, `safety_events`, `clock_reports`, `errors`, `log`), causing monotonic memory growth.
2. **Result-counter saturation hazard:** `app_runtime.rs` detected new command results using `c.results.len() > prev_results_len`, which stops firing once a bounded `results` buffer reaches capacity.

### Files Modified
- `clients/core/src/session.rs`: Converted all 9 event buffers to bounded `VecDeque`s (`MAX_LOG_ENTRIES = 512`, `MAX_SAFETY_EVENTS = 512`, `MAX_EVENT_HISTORY = 256`) using `push_bounded` and safety-preserving `push_safety_bounded` (retains `Confirm`/`Block`/`withdrawn` events ahead of routine `Allow` ticks), added monotonic `results_total` / `total_results()`, and added `drain_consumed_events()`.
- `clients/windows/src/ui/app_runtime.rs`: Replaced `prev_results_len` with monotonic `prev_results_total`, added `BgMsg::ClientLog` draining via `c.drain_consumed_events()`, and unified bounded `push_bounded_log(..., 200)` for `brain_log_lines` and `client_log_lines`.
- `clients/core/tests/session_fake.rs`: Added `session_event_buffers_stay_bounded_preserve_safety_and_advance_total_results`.

### Verification Executed (Phase 4)
- `cargo test -p freefall-client-core` -> **70 unit + 10 `brain_e2e` + 33 `session_fake` + 5 `spec` tests passed** (0 failed).
- `cargo test -p freefall-windows` -> **152 unit + 2 integration + 1 binary + 5 fixture tests passed** (0 failed).
- `cargo clippy -p freefall-client-core -p freefall-windows --all-targets -- -D warnings` -> **passed with 0 warnings/errors**.

---

## Phase 5 — Atomic Storage and Data Integrity

### Identified Vulnerabilities & Root Causes
1. **Non-atomic pre-rename file deletion:** `write_atomic_private` (`store.rs`), `UpdateState::save` (`updater_core.rs`), and `save_readiness` (`win/readiness.rs`) deleted existing files via `std::fs::remove_file` before calling `std::fs::rename`. A crash, power loss, or transient antivirus lock between delete and rename caused total data loss of settings, history, memory, update state, or readiness metadata.
2. **Pre-ACL exposure & missing lock retry:** `write_atomic_private` re-applied private ACLs after rename instead of strictly before replacement and had no retry backoff for transient Windows `ERROR_SHARING_VIOLATION` / `ERROR_LOCK_VIOLATION` / `ERROR_ACCESS_DENIED` locks.
3. **Excessive history rewrites:** `HistoryStore::update_task`, `record_step`, and `apply_clock` rewrote the full `history.json` on identical updates and intermediate active ticks, and `app_runtime.rs` called `m.history.save()` redundantly right after `update_task`.

### Files Modified
- `clients/windows/src/ui/store.rs`: Rewrote `write_atomic_private` with unique temp paths, `sync_all()`, pre-commit `protect_private_path(&tmp, false)` for private files, `ReplaceFileW` (preserving existing permissions on existing non-private targets) / `MoveFileExW` (`MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH`), transient Win32 lock backoff retries, and RAII temp cleanup. Added change detection and dirty coalescing to `HistoryStore` (`dirty`, `save_if_dirty()`).
- `clients/windows/src/updater_core.rs`: Delegated `UpdateState::save()` to `write_atomic_private`.
- `clients/windows/src/win/readiness.rs`: Delegated `save_readiness()` to `write_atomic_private`.
- `clients/windows/src/ui/app_runtime.rs`: Removed redundant `m.history.save()` after `update_task` and flushed `save_if_dirty()` on clean shutdown.
- Regression tests added in `store.rs` (`phase5_atomic_persistence_settings_history_and_lock_recovery`) and `updater_core.rs` (`swap_backup_two_failure_rollback_and_confirm` atomic overwrite checks).

### Verification Executed (Phase 5)
- `cargo test -p freefall-windows` -> **153 unit + 2 integration + 1 binary + 5 fixture tests passed** (0 failed).
- `cargo clippy -p freefall-windows --all-targets -- -D warnings` -> **passed with 0 warnings/errors**.

---

## Phase 6 — Windows Display and Capture

### Identified Bugs & Root Causes
1. **Hardcoded Monitor 1 selection:** `app_runtime.rs::connect_session` hardcoded `display: 1` for both `CaptureScope::Private` and `CaptureScope::FullScreen`, ignoring multi-monitor targets (`WinCapture::target_display`) and cursor position. `runner.rs` also fell back to `1` implicitly instead of reading `displays.first()`.
2. **`MAX_EDGE` mismatch with Python brain:** Windows `frame::MAX_EDGE` was `1920` while Python brain (`src/freefall/config.py`, `src/freefall/live/interactions.py`) enforces `1280`, causing unnecessary oversize frames / double-resize coordinate drift.
3. **False `ax.query` advertisement:** `Client::declared_capabilities()` always advertised `"ax.query"` even in FullScreen mode where `ax_query` refuses arbitrary apps and returns empty `[]`, stalling `Resolver` on useless 2s round-trips.
4. **Stale WGC streams across mode switches:** `WinCapture::capture_prepared` retained window streams (`hwnd > 0`) forever when switching from Private to FullScreen and retained monitor streams (`key < 0`) during Private mode.

### Files Modified
- `clients/core/src/privacy.rs`: Exposed `private_display`, added `display_at_point()` and `resolve_display()`, and added multi-monitor unit tests.
- `clients/core/src/session.rs` & `clients/core/src/runner.rs`: Restricted `"ax.query"` capability advertisement strictly to Private mode in `declared_capabilities()`, added `sync_fullscreen_cursor_display()`, and resolved initial FullScreen display dynamically.
- `clients/windows/src/frame.rs`: Updated `MAX_EDGE = 1280` and verified `fit()` + `Mapping::to_global()` coordinate mapping on portrait/landscape/offset displays.
- `clients/windows/src/winlist.rs` & `clients/windows/src/win/capture.rs`: Added `retain_stream_key()` + tests and pruned stale window/monitor WGC streams in both FullScreen and Private capture paths.
- `clients/windows/src/ui/{store.rs, model.rs, app_runtime.rs}` & `clients/windows/tests/e2e_windows.rs`: Added `AppSettings::capture_display`, `UiCommand::SetCaptureDisplay`, cursor/target-aware display resolution in `connect_session()`, dynamic cursor-monitor refresh when idle, and updated e2e cap check to `frame::MAX_EDGE`.
- `clients/core/tests/session_fake.rs`: Verified FullScreen omits `"ax.query"` and Private advertises both `"ax.query"` and `"ax.elements"`.

### Verification Executed (Phase 6)
- `cargo test -p freefall-client-core` -> **71 unit + 10 `brain_e2e` + 33 `session_fake` + 5 `spec` tests passed** (0 failed).
- `cargo test -p freefall-windows` -> **154 unit + 2 + 1 + 5 integration tests passed** (0 failed).
- `cargo clippy -p freefall-client-core -p freefall-windows --all-targets -- -D warnings` -> **passed with 0 warnings/errors**.

---

## Phase 7 — URL and Shell Security (Completed)

### Vulnerabilities Identified
1. **Quote & Encoded-Delimiter Bypass in URLs:** Neither core `validate_open_url` nor Windows `shell_target::validate_url` rejected unencoded or percent-encoded quote/HTML characters (`"`, `'`, `` ` ``, `%22`, `%27`, `%60`, `<`, `>`) or UNC paths (`\\`), and Windows duplicated URL validation logic separately from `freefall-client-core`.
2. **Unsafe `.cmd` / `.bat` Browser Targets:** `resolve_on_path` probed `{clean}.cmd` alongside `.exe`, allowing malicious `.cmd`/`.bat` shims on `PATH` or user overrides to be executed with `ShellExecuteExW` as browser binaries.
3. **Unvalidated UI External Shell Launches:** `app_runtime::open_shell_uri` forwarded arbitrary strings directly to `ShellExecuteW` without restricting URI schemes to `https://` or `ms-settings:`.

### Root Causes
- Duplicated validation rules between `clients/core/src/session.rs` and `clients/windows/src/shell_target.rs`.
- `resolve_on_path` in `win/shell.rs` shared the general app lookup suffix list (`.exe`, `.cmd`, raw name) with browser binary resolution.
- `open_shell_uri` lacked an allowlist check matching desktop action URL hardening.

### Fixes Implemented
- **Shared Core URL Validation (`clients/core/src/session.rs`):** Exported `validate_open_url` and `validate_open_url_max`, blocking `\\` UNC paths plus raw and percent-encoded quote/delimiter characters (`"`, `'`, `` ` ``, `%22`, `%27`, `%60`, `<`, `>`).
- **Windows Validation & URI Allowlist (`clients/windows/src/shell_target.rs`):** Replaced duplicate URL validation logic with delegation to `freefall_client_core::session::validate_open_url`; added `is_safe_browser_path` (permits `.exe` only) and `validate_external_shell_uri` (permits only validated `https://` URLs and valid `ms-settings:` URIs); added malicious-input regression tests.
- **Safe Browser Resolution (`clients/windows/src/win/shell.rs`):** Added thread-safe `resolve_on_path_in_var` and `resolve_browser_executable_in_path` (`exe_only = true`) filtering `.cmd`/`.bat`/non-`.exe` shims on `OpenIntent::UrlInBrowser` and `resolve_running_browser_path`, with `.cmd`/`.bat` refusal unit tests.
- **UI Launch Gating (`clients/windows/src/ui/app_runtime.rs`):** Gated `open_shell_uri()` through `crate::shell_target::validate_external_shell_uri()`.

### Files Modified
- `clients/core/src/session.rs`
- `clients/windows/src/shell_target.rs`
- `clients/windows/src/win/shell.rs`
- `clients/windows/src/ui/app_runtime.rs`

### Verification Executed (Phase 7)
- `cargo test -p freefall-client-core` -> **71 unit + 10 `brain_e2e` + 33 `session_fake` + 5 `spec` tests passed** (0 failed).
- `cargo test -p freefall-windows` -> **155 unit + 2 `brain_connection_hint` + 1 `brain_platform` + 5 `e2e_windows` tests passed** (0 failed).
- `cargo clippy -p freefall-client-core -p freefall-windows --all-targets -- -D warnings` -> **passed with 0 warnings/errors**.

---

## Phase 8 — HTTP Connection Pooling (Completed)

### Vulnerabilities / Issues Identified
1. **Per-Request TCP/TLS Setup:** `OpenAIResponses.stream`, `JevDecider.decide`, `LocalWhisper.transcribe` (via `async with self._client()`), and `probe_local` constructed new `httpx.AsyncClient` instances per request instead of reusing the pooled `_http.client()`.
2. **Thread Race & Socket Leaks on Pool Management:** `_http._clients` lacked a thread lock across concurrent active event loops, `serve()` shutdown did not invoke `aclose_all()`, and temporary `voice_check()` loops left pooled clients until GC.

### Root Causes
- Separate `AsyncClient` context managers written before `_http.client()` pooling was standardized across adapters.
- `_clients` only cached one loop per `base_url` without synchronization across concurrent threads or closed-loop pruning on `aclose_all()`.

### Fixes Implemented
- **Thread-Safe & Multi-Loop Pool (`src/freefall/providers/_http.py`):** Added `_pool_lock` and `_loop_clients` (`WeakKeyDictionary`) so concurrent active loops isolate their own pooled `AsyncClient` instances while keeping `_clients` intact for single/sequential loops; pruned closed loops in `aclose_all()`, enforced `follow_redirects=False` and loopback `trust_env=False`, and fixed `post_json()` `timeout=0` falsy handling (`timeout_for(url) if timeout is None else timeout`).
- **Pooled Adapters (`openai_responses.py`, `jev.py`, `stt.py`):** Replaced per-request `httpx.AsyncClient` construction in `OpenAIResponses.stream()`, `JevDecider.decide()`, `LocalWhisper.transcribe()`, and `probe_local()` with pooled `_http.client()`, preserving per-call timeouts and `follow_redirects=False`.
- **Lifecycle Cleanup (`server/__init__.py`, `cli.py`):** Added `await aclose_all()` in `serve()` shutdown `finally:` and `voice_check()` probe runner.
- **Test Updates & Regressions (`test_http_client_loops.py`, `test_openai_adapters.py`, `test_nemotron_decider.py`, `test_model_errors.py`, `test_voice_session_errors.py`):** Updated mock targets from non-pooled `httpx.AsyncClient` to pooled adapter `client`; fixed `test_voice_session_errors.py` pre-existing failure where `live.transcript` precedes `"error"`; added HTTP/1.1 TCP keep-alive socket reuse, concurrent multi-thread loop isolation, and adapter pooling tests.

### Files Modified
- `src/freefall/providers/_http.py`
- `src/freefall/providers/openai_responses.py`
- `src/freefall/decide/jev.py`
- `src/freefall/audio/stt.py`
- `src/freefall/server/__init__.py`
- `src/freefall/cli.py`
- `tests/test_http_client_loops.py`, `tests/test_openai_adapters.py`, `tests/test_nemotron_decider.py`, `tests/test_model_errors.py`, `tests/test_voice_session_errors.py`

### Verification Executed (Phase 8)
- `.venv\Scripts\python.exe -m pytest -o addopts="" -q -rs` across 14 Python test suites (`test_http_client_loops.py`, `test_openai_adapters.py`, `test_nemotron_decider.py`, `test_model_errors.py`, `test_model_blip_retry.py`, `test_providers.py`, `test_provider_sse.py`, `test_local_timeout_1225.py`, `test_voice_local.py`, `test_voice_session_errors.py`, `test_doctor_local_servers.py`, `test_gemini_providers.py`, `test_gemini_decider.py`, `test_server.py`) -> **321 passed, 12 skipped in 20.10s** (0 failed; skips: 2 macOS `say`/`afconvert`, 10 dev-repo `docs/` quick starts). `ruff` is not installed in `.venv`.

---

## Phase 9 — Windows Updater (Completed)

### Architectural Audit & Vulnerabilities Identified
1. **Authenticode Null-Publisher & Substring Bypass (`clients/windows/src/win/updater.rs`):** `install_staged_update()` skipped `verify_authenticode()` whenever `expected_publisher` was `None` (`if staged_exe.is_file() && expected_publisher.is_some()`), OR when `bin/freefall-windows.exe` did not exist. Additionally, `verify_authenticode()` silently ignored whitespace-only `Some("")` publishers and checked `.contains()` (allowing substring spoofing) instead of trimmed exact equality.
2. **Stubbed `DownloadAndStageUpdate` Handler (`clients/windows/src/ui/app_runtime.rs`, `command_box.rs`):** Clicking "Download" (`cb_open_update`) and dispatching `UiCommand::DownloadAndStageUpdate` only opened `notes_url` in a browser instead of invoking the signed Python download + SHA-256 + Authenticode verification pipeline.
3. **Unreachable Folder-Swap & Misleading Rollback UI (`updater_core.rs`, `app_runtime.rs`, `settings.rs`, `tray.rs`, `Freefall.wxs`):** Windows builds release `Freefall-windows-x64.msi` (`perMachine` MSI installed in `%ProgramFiles%\Freefall` with `<MajorUpgrade DowngradeErrorMessage="..." />`). Unprivileged in-process `fs::rename` swaps (`install_folder_swap`, `rollback_folder`, passing `exe.parent()` = `...\bin\`) cannot replace a running/locked `Program Files` MSI installation or roll back MSI upgrades. Keeping `RollbackUpdate` UI/tray code created dead misleading controls.

### Fixes Implemented
- **Unconditional Authenticode Verification (`clients/windows/src/win/updater.rs`):** Hardened `verify_authenticode()` to always invoke `WinVerifyTrust` (`WTD_REVOKE_WHOLECHAIN`) and verify the certificate chain (`verify_signer_certificate`) even when `expected_publisher` is `None`; explicitly reject empty/whitespace publisher strings; enforce trimmed case-insensitive equality (`eq_ignore_ascii_case`). Added `verify_staged_download()` and `download_and_stage_update()` enforcing owner-private ACLs (`protect_private_path`), SHA-256 check (`verify_file_sha256`), and unconditional Authenticode check while deleting any unverified file on failure.
- **Wired Verified Staging Pipeline (`clients/windows/src/ui/{app_runtime.rs, command_box.rs, model.rs}`):** Added `BgMsg::UpdateStaged`, `UpdateUiState::staged_path`, and `trigger_download_and_stage_update()`; wired `"cb_open_update"` and Settings About click when an update is available to `UiCommand::DownloadAndStageUpdate`.
- **Removed Unreachable Folder-Swap Rollback (`updater_core.rs`, `win/updater.rs`, `ui/{model.rs, tray.rs, settings.rs, app_runtime.rs}`):** Removed `install_folder_swap`, `rollback_folder`, `UpdateState`, `UpdateHealth`, `record_launch`, `record_brain`, `UiCommand::RollbackUpdate`, `TrayAction::RollbackUpdate`, and Settings rollback UI while keeping `CheckStatus`, `DownloadedAsset`, `parse_check_json`, `parse_download_json`, `verify_file_sha256`, and `sha256_hex`.

### Files Modified
- `clients/windows/src/win/updater.rs`
- `clients/windows/src/updater_core.rs`
- `clients/windows/src/ui/app_runtime.rs`
- `clients/windows/src/ui/model.rs`
- `clients/windows/src/ui/tray.rs`
- `clients/windows/src/ui/settings.rs`
- `clients/windows/src/ui/command_box.rs`

### Verification Executed (Phase 9)
- `cargo test -p freefall-windows` -> **156 unit + 2 `brain_connection_hint` + 1 `brain_platform` + 5 `e2e_windows` tests passed** (0 failed).
- `cargo clippy -p freefall-windows --all-targets -- -D warnings` -> **passed with 0 warnings/errors**.
- `.venv\Scripts\python.exe -m pytest -o addopts="" -q -rs tests/test_update.py` -> **60 passed** (0 failed, 0 skipped).

---

## Phase 10 — Testing and Code Quality (Completed)

### Issues Identified & Root Causes
1. **Windows Defender test block (`freefall-gate`):** Embedded command-like string literals and decoy command strings inside `clients/brain/gate/src/{deny.rs, rules.rs}` (`decoys.json`) triggered Windows Defender behavioral heuristics when compiling/executing the debug test binary.
2. **Duplicated security/protocol helpers & custom JSON parser:** `Disclosure` company classification (`company`, `model_company`, `is_offline_vendor`, `is_self_hosted_vendor`, `is_loopback`) and `ConsentSet` tracking were duplicated across `freefall-client-core` and `freefall-windows`, the default brain WebSocket URL was literal-duplicated in `ui/settings.rs` instead of `DEFAULT_BRAIN_URL`, and `clients/windows/src/json_mini.rs` duplicated JSON parsing/serialization despite `serde_json` already existing in the workspace.
3. **Oversized `ui/store.rs` and coupled `ui/app_runtime.rs` state transitions:** `ui/store.rs` (4,578 lines) mixed atomic file I/O, settings, history, memory, providers, disclosure, speech installation, WinHTTP probes, and diagnostic reports in a single file (`parse_data_id_models_json` logic also duplicated), while pure runtime state transitions (`VoiceLiveTracker`, overlay events, brain events, disclosure acceptance/dismissal, updater status, API key/model probe handling) were embedded inline inside `RuntimeHost` methods requiring a live Win32 message loop.
4. **Push-to-talk event contract drift & Win32 acting-lock race in tests:** `Session.listen()` in `src/freefall/server/session.py` emitted an extra `live.transcript` event on push-to-talk (`test_ptt_overlay_fits.py`, `test_speech_fallback.py` expected upstream behavior), and `tests/test_acting_lock.py` waited only on the `uv` launcher shim PID after `taskkill /T /F` rather than waiting on the grandchild Python kernel process handle.

### Fixes Implemented
- **Runtime Fixture Extraction (`freefall-gate`):** Extracted Defender-sensitive test cases into `clients/brain/gate/tests/fixtures/unit_cases.json` loaded at test runtime (`src/deny.rs`, `src/rules.rs`).
- **Workspace Shared Primitives (`freefall-client-core`, `freefall-protocol`, `freefall-windows`):** Exported shared `ConsentSet` (`clients/core/src/consent.rs`) and `disclosure` helpers (`clients/core/src/disclosure.rs`), reused `DEFAULT_BRAIN_URL` in `clients/windows/src/ui/settings.rs`, added `serde_json.workspace = true` to `clients/windows/Cargo.toml` (0 new crates in `Cargo.lock`), removed `clients/windows/src/json_mini.rs`, and migrated `readiness_core.rs`, `updater_core.rs`, `selftest.rs`, `win/speech.rs`, `ui/app_runtime.rs`, and `ui/store/*` to `serde_json`.
- **Modular `ui/store/` & Extracted `ui/state.rs`:** Split `ui/store.rs` into `clients/windows/src/ui/store/{mod.rs, atomic.rs, settings.rs, memory.rs, history.rs, providers.rs, disclosure.rs, onboarding.rs, speech.rs, http_probe.rs, agents.rs, report.rs, tests.rs}` preserving public re-exports and unifying `parse_data_id_models_json`. Extracted `VoiceLiveTracker` (including deterministic `step_vad`), `apply_overlay_ui_event`, `apply_brain_event`, `apply_status_changed`, `apply_live_error`, `apply_key_checked`, `apply_models_detected`, `apply_update_checked`, `apply_update_staged`, `apply_disclosure_choice`, `push_bounded_log`, `command_is_open`, `command_needs_desktop_yield`, and `format_live_fallback_message` into `clients/windows/src/ui/state.rs`.
- **Windows UI Runtime Integration Tests:** Added `clients/windows/tests/ui_runtime.rs` covering cloud disclosure gating (`OpenAI` + `Google` grounder/STT recipients & `AcceptDisclosure`/`DismissDisclosure` persistence), `BrainEvent` history/Guide-yield/Live-fallback transitions, `OverlayUiEvent` + `MemoryStore` secret filtering, deterministic `VoiceLiveTracker::step_vad` speech/silence/cooldown cycles, updater staging/Authenticode refusal + file deletion, API key/model auto-detection, and headless Direct2D offscreen rendering (`CommandBox`, `Settings`, `Onboarding`, `Disclosure`) + `ViewEvent` dispatch.
- **Python Push-to-Talk & Win32 Process-Tree Sync:** Removed extra `live.transcript` emission from `Session.listen()` in `src/freefall/server/session.py`, restored upstream assertion in `tests/test_voice_session_errors.py`, updated `tests/test_session_windows_voice.py` to match `events == []`, and added deterministic Win32 child-handle `WaitForSingleObject` teardown sync in `tests/test_acting_lock.py`.

---

## Final Engineering Summary (Required Deliverables 1–9)

### 1. All Identified Vulnerabilities
1. Implicit Gemini visual grounder bypassing `--only-named-hosted` and leaking screenshots during local Ollama and OpenAI sessions.
2. Unscoped Credential Manager forwarding (`brain_key_accounts`) leaking unselected provider API keys and disabling `--decider local`.
3. Cloud STT fallback bypassing `voice_local` / `Local` / `Demo` safeguards; incomplete cloud recipient lists in `Disclosure::recipients()` and premature `SetLive` consent gating.
4. Worker-vs-UI window-yield race condition letting Drive/Live mouse and keyboard actions run before Freefall minimized/hid its window; missing self-PID target checks in FullScreen Drive mode.
5. Unbounded WinHTTP timeouts (`0` infinite / missing `WinHttpSetTimeouts`), ignored `WinHttpAddRequestHeaders` errors, and unvalidated CR/LF/NUL characters in API keys and headers.
6. Unbounded `Client` session event vectors and saturating `results.len() > prev_results_len` indexing over long multi-hour runs.
7. Non-atomic pre-rename deletion (`remove_file` before `rename`) in settings, history, memory, update state, and readiness storage, plus missing transient AV/sharing lock retries and pre-commit ACL hardening.
8. Hardcoded Monitor 1 capture, 1920px vs 1280px `MAX_EDGE` scale mismatch, false `ax.query` advertisement in FullScreen mode, and stale WGC stream retention across mode switches.
9. Missing rejection of raw/encoded quote and HTML delimiters (`"`, `'`, `` ` ``, `%22`, `%27`, `%60`, `<`, `>`) and UNC paths in URLs; `.cmd`/`.bat` browser shim execution via `PATH`; unvalidated UI `ShellExecuteW` URIs (`https://`, `ms-settings:`).
10. Per-request `httpx.AsyncClient` creation without connection pooling, unclosed pooled clients on `serve()` / `voice_check()` shutdown, and cross-loop/thread safety risks in `_http.py`.
11. Authenticode null-publisher bypass and `.contains()` substring certificate matching in `win/updater.rs`, stubbed `DownloadAndStageUpdate` opening a browser tab, and unreachable `perMachine` MSI folder-swap/rollback UI.
12. Windows Defender false-positive block on hardcoded gate test fixtures, monolithic `ui/store.rs` + coupled `app_runtime.rs` state logic, and extra push-to-talk `live.transcript` breaking upstream session protocol contracts.

### 2. Root Causes
- Default `gemini:gemini-3-flash-preview` grounder and `gemini-live:gemini-4-live` live defaults were not stripped by `keep_unnamed_local()` or gated in `_live_grounder()`.
- `run_queue()` executed on the background worker thread asynchronously from UI window minimization, while `win/input.rs` omitted self-PID checks in FullScreen mode.
- Duplicated WinHTTP request code passed zero/missing timeouts without input sanitization.
- `Client` accumulated `Vec` logs/events without eviction and `app_runtime.rs` compared bounded vector lengths instead of a monotonic total counter.
- Storage helpers unlinked destination files before renaming instead of calling Win32 `ReplaceFileW` / `MoveFileExW(..., MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH)` on synced, ACL-protected temp files.
- Display resolution, URL validation, vendor disclosure helpers, JSON parsing, and UI state transitions were duplicated or embedded inline inside `app_runtime.rs` / `store.rs`.
- `verify_authenticode` was gated on `expected_publisher.is_some()` and checked substring match; Windows MSI installers (`perMachine` in `Program Files`) could not use unprivileged folder swaps.

### 3. Files Modified
- **Python Backend (`src/freefall/`):** `cli.py`, `config.py`, `safety/egress.py`, `server/__init__.py`, `server/session.py`, `providers/_http.py`, `providers/openai_responses.py`, `decide/jev.py`, `audio/stt.py`, `live/agent.py`, `live/gemini.py`, `live/resolve.py`, `brain/prompt.py`, plus Windows porting modules updated earlier (`_win32.py`, `accounts.py`, `act/{ax.py,focus.py,windows.py}`, `app_status.py`, `audio/{early.py,local_speech.py,utterance.py}`, `brain/loop.py`, `capture/backends.py`, `datadir.py`, `elements.py`, `instant.py`, `live/__init__.py`, `point/{__init__.py,dexter.py,wire.py}`, `providers/{chatgpt.py,gemini.py,gemini_computer_use.py,gemini_live.py}`, `safety/gate.py`, `server/dispatch.py`, `tasks/{__init__.py,routines.py}`, `telemetry.py`).
- **Rust Workspace Core & Gate (`clients/`):** `clients/Cargo.lock`, `clients/core/src/{consent.rs,disclosure.rs,privacy.rs,runner.rs,session.rs}`, `clients/core/tests/session_fake.rs`, `clients/brain/gate/src/{deny.rs,rules.rs}`, new `clients/brain/gate/tests/fixtures/unit_cases.json`, `clients/protocol/src/{brain.rs,lib.rs}`.
- **Rust Windows Client (`clients/windows/`):** `Cargo.toml`, `src/lib.rs`, `src/frame.rs`, `src/keys.rs`, `src/readiness_core.rs`, `src/shell_target.rs`, `src/updater_core.rs`, `src/winlist.rs`, `src/win/{capture.rs,input.rs,readiness.rs,shell.rs,speech.rs,updater.rs}`, `src/ui/{mod.rs,model.rs,app_runtime.rs,command_box.rs,onboarding.rs,overlay.rs,render.rs,selftest.rs,settings.rs,tray.rs}`, new `src/ui/state.rs`, split `src/ui/store/{mod.rs,agents.rs,atomic.rs,disclosure.rs,history.rs,http_probe.rs,memory.rs,onboarding.rs,providers.rs,report.rs,settings.rs,speech.rs,tests.rs}` (replacing removed `src/ui/store.rs` and `src/json_mini.rs`), `tests/e2e_windows.rs`, and new `tests/ui_runtime.rs`.
- **Tests:** `tests/test_acting_lock.py`, `tests/test_hosted_services_disclosed_1250.py`, `tests/test_http_client_loops.py`, `tests/test_live_agent_refs.py`, `tests/test_model_errors.py`, `tests/test_nemotron_decider.py`, `tests/test_openai_adapters.py`, `tests/test_session_windows_voice.py`, `tests/test_voice_session_errors.py`.

### 4. Fixes Implemented
Implemented end-to-end across Phases 1–10 (detailed in each Phase section above): explicit grounder/key/disclosure isolation (`Phase 1`), worker-to-UI command yield gate + self-HWND input rejection (`Phase 2`), unified WinHTTP timeouts + CR/LF rejection + 3-model Gemini probe cap (`Phase 3`), bounded `VecDeque` event buffers + monotonic `results_total` (`Phase 4`), synced/ACL-protected atomic Win32 file replacement (`Phase 5`), dynamic cursor/target display selection + `1280` `MAX_EDGE` + Private-only `ax.query` + WGC stream pruning (`Phase 6`), shared URL delimiter hardening + `.exe`-only browser resolution + external `ShellExecuteW` URI allowlist (`Phase 7`), thread-safe multi-loop HTTP connection pooling + lifecycle close (`Phase 8`), unconditional `WinVerifyTrust` Authenticode enforcement + verified update staging + removal of unreachable MSI folder-swap rollback (`Phase 9`), and fixture extraction + `serde_json` unification + `ui/store` & `ui/state` modularization + `ui_runtime` D2D/state integration tests (`Phase 10`).

### 5. Tests Executed
1. **Rust Formatting Check (Phase 10 modules):**
   `rustfmt --edition 2024 --config-path clients/rustfmt.toml --check clients/windows/src/ui/state.rs clients/windows/tests/ui_runtime.rs clients/windows/src/ui/mod.rs clients/windows/src/ui/store/*.rs`
2. **Workspace Cargo Format Check:**
   `cargo fmt --check` (from `c:\rust project\freefall\clients`)
3. **Full Rust Workspace Test Suite (offline & locked):**
   `cargo test --workspace --locked --offline --no-fail-fast` (from `c:\rust project\freefall\clients`)
4. **Full Rust Workspace Clippy Check (all targets, warnings denied):**
   `cargo clippy --workspace --locked --offline --all-targets -- -D warnings` (from `c:\rust project\freefall\clients`)
5. **Full Python Test Suite:**
   `.\.venv\Scripts\python.exe -m pytest -o addopts="" -q -rs` (from `c:\rust project\freefall`)

### 6. Test Results
- **Phase 10 Rust Formatting (`rustfmt`):** **Passed (`exit 0`)** on `ui/state.rs`, `tests/ui_runtime.rs`, `ui/mod.rs`, and all 13 `ui/store/*.rs` submodules. Workspace-wide `cargo fmt --check` (`exit 1`) still flags pre-existing/earlier formatting differences in other workspace files (`fakes.rs`, `lines.rs`, etc.).
- **Cargo Workspace Tests (`cargo test --workspace --locked --offline --no-fail-fast`):** **424 passed, 0 failed, 1 ignored** (`exit 0`, duration `2m22s`):
  - `freefall-client-core`: `71` unit + `10` `brain_e2e` + `33` `session_fake` + `5` `spec` = **119 passed**, 0 failed.
  - `freefall-gate`: `28` unit + `1` `backtracking` (`1` ignored in debug: `timing: make ci-rust and test-gate-parity run it with --release`) + `13` `parity` = **42 passed**, 1 ignored, 0 failed.
  - `freefall-lines`: `10` unit + `7` `act_parity` + `6` `parity` = **23 passed**, 0 failed.
  - `freefall-linux`: `54` unit + `1` `bare_launch` (+ `0` main, `0` `xvfb_e2e` on Windows) = **55 passed**, 0 failed.
  - `freefall-protocol`: `3` unit + `5` `spec` = **8 passed**, 0 failed.
  - `freefall-pycompat`: `7` unit = **7 passed**, 0 failed.
  - `freefall-windows`: `155` unit + `2` `brain_connection_hint` + `1` `brain_platform` + `5` `e2e_windows` + `7` `ui_runtime` = **170 passed**, 0 failed.
  - All workspace doc-test suites reported `0 tests` (`0 failed`).
- **Cargo Clippy (`cargo clippy --workspace --locked --offline --all-targets -- -D warnings`):** **Passed with 0 warnings / 0 errors (`exit 0`)**.
- **Full Python `pytest` (`.\.venv\Scripts\python.exe -m pytest -o addopts="" -q -rs`):** **5,048 passed, 64 skipped, 0 failed** (`exit 0`, `455.78s`).
  - All 64 skips were platform/environment guards: macOS-only `Freefall.app`/`hdiutil`/`say`/`afconvert` (9), POSIX `sh`/FIFOs/PTY/`chmod`/AppImage (40), missing `shellcheck`/dev-repo `docs/`/`migrate_monorepo`/protocol-doc fixtures (15). `ruff` is not installed in `.venv`.

### 7. Remaining Limitations
- **Offline/No Live Cloud Keys:** Live Gemini, Gemini Live WebSocket, OpenAI, Anthropic, DeepSeek, Deepgram, and Groq endpoints were not exercised end-to-end against remote vendor servers (HTTP/adapter/UI probes validated against unit parsers and mocked/loopback HTTP servers).
- **Hardware & OS Interactive Bounds:** Live multi-monitor hotkey capture, interactive microphone speech recognition/TTS playback loops, and `perMachine` MSI elevation/installation against `%ProgramFiles%\Freefall` were not run interactively; `run_app()` Win32 HWND message pump was exercised through modular `ui::state` + D2D offscreen tests rather than launching a windowed GUI session in CI.
- **Tooling & Formatting Scope:** `ruff` is not installed in `.venv`; workspace-wide `cargo fmt --check` still reports pre-existing formatting diffs in files outside Phase 10's newly modularized Rust files; `freefall-gate`'s release-mode backtracking timing benchmark is skipped in unoptimized debug runs.

### 8. Unresolved Security Concerns
- **Signed Release Certificate Dependency:** Hardened `win::updater::verify_authenticode()` unconditionally enforces `WinVerifyTrust` (`WTD_REVOKE_WHOLECHAIN`) and exact trimmed signer matching; unsigned test/dev binaries are rejected and deleted on staging, so auto-update staging cannot succeed in production until releases are signed with an Authenticode-trusted certificate matching the release manifest `publisher`.
- **Desktop Automation Trust Boundary:** Once the user accepts disclosure and consents to Drive/Live control, the agent acts with the user's Windows desktop privileges; runtime containment relies on `freefall-gate`, `win/input.rs` self-PID/target refusal, `acting.lock`, and double-`Esc` Emergency Stop rather than OS-level UIPI/AppContainer isolation.
- **Cosmetic Lint Debt:** Remaining non-Phase-10 `cargo fmt --check` diffs should be cleaned up before enabling a strict repo-wide `cargo fmt --check` CI gate.

### 9. Production-Readiness Assessment
**Verdict: Code-ready for Windows release pending release signing and live API/MSI smoke verification.**
All 10 hardening phases (cloud egress/key isolation, command-yield synchronization and self-target protection, bounded WinHTTP + injection rejection, bounded memory buffers, atomic ACL-safe persistence, synchronized multi-monitor capture/coordinate mapping, URL/shell sanitization, pooled multi-loop HTTP clients, unconditional Authenticode updater staging, modularized UI runtime + regression suites) are complete and verified (`424` Rust tests passing, `0` Clippy warnings, `5,048` Python tests passing, `0` failures). Final release promotion only requires signing the Windows MSI artifact with the production Authenticode certificate and performing a live smoke pass (API key probe, voice PTT/Live, multi-monitor Drive, and signed MSI upgrade) with production credentials.
