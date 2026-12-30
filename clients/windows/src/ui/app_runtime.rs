//! Live Voxis Windows GUI application runtime:
//! single-instance guard, hidden tray owner HWND + Win32 message loop,
//! 60Hz Direct2D `OverlayHost`, Command Box, Onboarding, Settings, History,
//! Disclosure gate, and background Brain + Session + Hotkey Monitor worker.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::rc::Rc;
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use voxis_client_core::backend::Backends;
use voxis_client_core::owner;
use voxis_client_core::privacy::CaptureScope;
use voxis_client_core::protocol::{BrainEvent, Mode, Point};
use voxis_client_core::safety::ConfirmPolicy;
use voxis_client_core::session::{Client, ClientConfig, PumpOutcome};
use voxis_client_core::transport::{WsTransport, loopback_addr};
use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    ASFW_ANY, AllowSetForegroundWindow, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, FindWindowW,
    GetForegroundWindow, GetMessageW, GetWindowThreadProcessId, IsIconic, IsWindow, KillTimer, MSG, PostMessageW,
    PostQuitMessage, RegisterClassW, SW_MINIMIZE, SW_RESTORE, SW_SHOWNORMAL, SetForegroundWindow, SetTimer,
    TranslateMessage, WM_APP, WM_LBUTTONUP, WM_RBUTTONUP, WNDCLASSW, WS_EX_TOOLWINDOW, WS_POPUP,
};
use windows::core::{PCWSTR, w};

use super::command_box::{COMMAND_BOX_HEIGHT, COMMAND_BOX_WIDTH, handle_command_box_event, paint_command_box};
use super::controls::{UiWindow, WindowChrome};
use super::history::{HISTORY_HEIGHT, HISTORY_WIDTH, handle_history_event, paint_history};
use super::model::{
    AppModel, ConnectionStatus, DemoPhase, FirstLookPhase, GuidePhase, KeyCheckPhase, SettingsTab, UiCommand,
};
use super::onboarding::{
    DISCLOSURE_HEIGHT, DISCLOSURE_WIDTH, ONBOARDING_HEIGHT, ONBOARDING_WIDTH, handle_disclosure_event,
    handle_onboarding_event, paint_disclosure_dialog, paint_onboarding,
};
use super::overlay::{OverlayHost, OverlayShared, WinOverlayBackend};
use super::render::{D2DEngine, clipboard_set_text};
use super::settings::{SETTINGS_HEIGHT, SETTINGS_WIDTH, handle_settings_event, paint_settings};
use super::state::{
    VoiceLiveTracker, apply_brain_event, apply_disclosure_choice, apply_key_checked, apply_live_error,
    apply_models_detected, apply_overlay_ui_event, apply_status_changed, apply_update_checked, apply_update_staged,
    command_is_open, push_bounded_log,
};
use super::store::{
    APP_VERSION, AgentAccount, AgentCli, AppSettings, CaptureMode, CompanionSettings, HistoryStore, LaunchAtLogin,
    MemoryStore, ModelChoice, ModelPicks, ModelProbeResult, OnboardingFlow, OnboardingStep, VoiceEngine,
    all_key_accounts, brain_keys_for_settings, check_api_key_http, default_memory_dir, now_epoch_ms,
    probe_agent_accounts, probe_provider_models_http, provider_by_name, provider_spec, resolve_stt_spec,
};
use super::theme::{BuddyState, reduce_motion};
use super::tray::{TrayAction, TrayIcon, WM_APP_TRAY};
use serde_json::Value;

use crate::brain::{self, StartedBrain};
use crate::hooks::{HotkeyAction, HotkeyBindings, HotkeyEvent};
use crate::readiness_core::ReadinessStatus;
use crate::updater_core::{CheckStatus, DownloadedAsset};
use crate::win;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const SINGLE_INSTANCE_MUTEX: PCWSTR = w!("Local\\VoxisAppSingleInstance");
const TRAY_WND_CLASS: PCWSTR = w!("VoxisTrayMessageWindowClass");
const TRAY_WND_TITLE: PCWSTR = w!("VoxisTrayMessageWindow");

const WM_APP_BG_WAKE: u32 = WM_APP + 61;
const WM_APP_ACTIVATE_EXISTING: u32 = WM_APP + 62;
const RUNTIME_TIMER_ID: usize = 91;

// ============================================================================
// Python Brain / CLI Locator & Isolated Child Env
// ============================================================================

pub fn find_python_exe() -> Option<PathBuf> {
    if let Ok(exe) = std::env::current_exe()
        && let Some(p) = brain::bundled_python(&exe)
    {
        return Some(p);
    }
    win::updater::resolve_python()
}

pub fn build_brain_command(
    python: &Path,
    addr: SocketAddr,
    token: &str,
    provider_spec: &str,
    stt_arg: Option<&str>,
    keys: &BTreeMap<String, String>,
) -> Command {
    build_brain_command_with_grounder(python, addr, token, provider_spec, stt_arg, None, keys)
}

pub fn build_brain_command_with_grounder(
    python: &Path,
    addr: SocketAddr,
    token: &str,
    provider_spec: &str,
    stt_arg: Option<&str>,
    grounder_arg: Option<&str>,
    keys: &BTreeMap<String, String>,
) -> Command {
    let mut cmd = brain::command(python, addr, token);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    // Strip any inherited *_API_KEY env variables (#1220 isolation guarantee)
    for (k, _) in std::env::vars_os() {
        let ks = k.to_string_lossy().to_ascii_uppercase();
        if ks.ends_with("_API_KEY") || all_key_accounts().iter().any(|a| *a == ks) {
            cmd.env_remove(&k);
        }
    }
    let mut supplied = Vec::new();
    for (k, v) in keys {
        if !v.trim().is_empty() {
            cmd.env(k, v.trim());
            supplied.push(k.as_str());
        }
    }
    supplied.sort_unstable();
    cmd.env("VOXIS_APP_KEYS", supplied.join(","));
    cmd.env("PYTHONUNBUFFERED", "1");
    cmd.args(["--app-provider", provider_spec]);
    let is_hosted_remote = !provider_spec.starts_with("fake")
        && !provider_spec.starts_with("ollama")
        && !provider_spec.starts_with("lmstudio")
        && !provider_spec.starts_with("vllm")
        && !provider_spec.starts_with("openai-compatible");
    if is_hosted_remote && !keys.contains_key("OPENAI_API_KEY") {
        cmd.args(["--decider", "local"]);
    }
    if let Some(stt) = stt_arg {
        cmd.env("VOXIS_STT_EARLY", "on");
        cmd.args(["--stt", stt]);
    }
    if let Some(grounder) = grounder_arg {
        cmd.args(["--grounder", grounder]);
    }
    cmd
}

fn append_session_log(kind: &str, line: &str) {
    let Some(base) = std::env::var_os("LOCALAPPDATA") else {
        return;
    };
    let dir = PathBuf::from(base).join("Voxis").join("logs");
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let path = dir.join("session.log");
    const MAX_LOG_BYTES: u64 = 512 * 1024;
    if std::fs::metadata(&path).is_ok_and(|m| m.len() >= MAX_LOG_BYTES) {
        let prev = dir.join("session.prev.log");
        let _ = std::fs::remove_file(&prev);
        let _ = std::fs::rename(&path, &prev);
    }
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(f, "{} [{kind}] {line}", now_epoch_ms());
    }
}

/// Syncs bottom-center voice equalizer state into `OverlayShared` without extra allocations.
fn sync_voice_bar_overlay(shared: &Arc<Mutex<OverlayShared>>, live: bool, listening: bool, speaking: bool, level: f32) {
    if let Ok(mut g) = shared.lock() {
        let active = live || listening || speaking;
        let changed = g.voice_live != active
            || g.voice_listening != listening
            || g.voice_speaking != speaking
            || (g.voice_level - level).abs() > 0.03;
        g.voice_live = active;
        g.voice_listening = listening;
        g.voice_speaking = speaking;
        g.voice_level = level;
        if changed {
            g.wake_overlay();
        }
    }
}

// ============================================================================
// Background Worker Messages & Session Control
// ============================================================================

enum SessionReq {
    StartOrReconnect(Box<SessionParams>),
    Ask {
        text: String,
        replay: bool,
        spoken: bool,
        routine_only: bool,
    },
    SetLive {
        on: bool,
        provider: String,
        speak: bool,
    },
    BeginTalk,
    EndTalk,
    StopTask,
    InsertAnswer(String),
    YieldAck {
        seq: u64,
    },
    UpdateMemory(String),
    UpdateHotkeys(HotkeyBindings),
    SetDrawingsVisible(bool),
    Shutdown,
}

#[derive(Clone)]
struct SessionParams {
    settings: AppSettings,
    brain_url: String,
    auto_start_brain: bool,
    provider: String,
    model: String,
    mode: Mode,
    drive_consent: bool,
    confirm_risky: bool,
    capture_mode: CaptureMode,
    capture_display: Option<u32>,
    private_app: String,
    draw_enabled: bool,
    draw_visible: bool,
    voice_out: bool,
    grounder: Option<String>,
    keys: BTreeMap<String, String>,
    memory_context: String,
}

enum BgMsg {
    StatusChanged(ConnectionStatus, Option<String>),
    BrainLog(String),
    ClientLog(String),
    BrainEvent(BrainEvent),
    YieldForCommands {
        seq: u64,
        has_open: bool,
    },
    LiveError(String),
    Listening(bool),
    HotkeyTriggered(HotkeyAction),
    AgentsProbed(BTreeMap<AgentCli, AgentAccount>),
    KeyChecked {
        account: String,
        verdict: super::store::KeyVerdict,
        saved: bool,
    },
    ModelsDetected {
        provider: String,
        result: Result<ModelProbeResult, String>,
    },
    ReadinessChecked(ReadinessStatus),
    SpeechLine {
        is_status: bool,
        line: String,
    },
    SpeechEnded,
    AudioAndVoices {
        devices: Vec<String>,
        voices: Vec<String>,
    },
    AppChoices(Vec<String>),
    AppNotes(Vec<(String, String)>, Option<String>),
    UpdateChecked(CheckStatus),
    UpdateStaged(Result<DownloadedAsset, String>),
}

// ============================================================================
// Runtime Host (UI Thread Only)
// ============================================================================

type BrainSig = (String, Option<String>, Option<String>, BTreeMap<String, String>);

struct OwnedBrain {
    started: StartedBrain,
    addr: SocketAddr,
    token: String,
    provider_spec: String,
    stt: Option<String>,
    grounder: Option<String>,
    keys: BTreeMap<String, String>,
}

struct RuntimeHost {
    engine: Rc<D2DEngine>,
    model: Rc<RefCell<AppModel>>,
    overlay_shared: Arc<Mutex<OverlayShared>>,
    overlay_host: Option<Box<OverlayHost>>,
    tray: Option<TrayIcon>,
    msg_hwnd: HWND,

    win_command_box: Option<UiWindow>,
    win_onboarding: Option<UiWindow>,
    win_settings: Option<UiWindow>,
    win_history: Option<UiWindow>,
    win_disclosure: Option<UiWindow>,

    session_tx: mpsc::Sender<SessionReq>,
    bg_rx: mpsc::Receiver<BgMsg>,
    bg_tx: mpsc::Sender<BgMsg>,
    speech_child: Arc<Mutex<Option<Child>>>,
    pending_after_disclosure: Option<UiCommand>,
    last_brain_sig: Option<BrainSig>,
    last_guide_tick: Option<Instant>,
    last_external_hwnd: Option<isize>,
    opened_from_hotkey: bool,
    speech_pipeline: win::audio::SharedAudioPipeline,
    live_state: VoiceLiveTracker,
}

thread_local! {
    static RUNTIME_PTR: RefCell<Option<Rc<RefCell<RuntimeHost>>>> = const { RefCell::new(None) };
}

pub fn run_app() -> i32 {
    // Acquire single-instance named mutex only in interactive app mode
    let mutex = unsafe { CreateMutexW(None, false, SINGLE_INSTANCE_MUTEX) };
    let already_running = unsafe { GetLastError() == ERROR_ALREADY_EXISTS };
    if already_running {
        if let Ok(existing) = unsafe { FindWindowW(TRAY_WND_CLASS, TRAY_WND_TITLE) }
            && !existing.0.is_null()
        {
            unsafe {
                let _ = PostMessageW(Some(existing), WM_APP_ACTIVATE_EXISTING, WPARAM(0), LPARAM(0));
            }
        }
        if let Ok(h) = mutex {
            let _ = unsafe { windows::Win32::Foundation::CloseHandle(h) };
        }
        return 0;
    }

    let _mutex_guard = MutexGuard(mutex.ok());

    let engine = match D2DEngine::new() {
        Ok(e) => Rc::new(e),
        Err(e) => {
            eprintln!("Direct2D init failed: {e}");
            return 1;
        }
    };

    let mut settings = AppSettings::load();
    let mut history = HistoryStore::new(HistoryStore::default_path());
    history.load();
    let memory = MemoryStore::new(default_memory_dir());

    let mut model = AppModel::new(settings.clone(), history, memory);
    for acc in all_key_accounts()
        .into_iter()
        .chain(["DEEPGRAM_API_KEY", "GROQ_API_KEY"])
    {
        if win::creds::get(acc).ok().flatten().is_some() {
            model.saved_keys.insert(acc.to_string());
        }
    }
    model.launch_at_login = LaunchAtLogin::is_on();
    settings = model.settings.clone();
    let onboarding_resume = if !settings.onboarded {
        Some(OnboardingFlow::resume(
            settings.onboarding_step.as_deref(),
            model.onboarding_facts(),
        ))
    } else {
        None
    };
    if let Some(flow) = onboarding_resume {
        model.onboarding = flow;
        model.onboarding_open = true;
    }

    let model_rc = Rc::new(RefCell::new(model));
    let overlay_shared = Arc::new(Mutex::new(OverlayShared::new()));
    if let Ok(mut g) = overlay_shared.lock() {
        g.apply_settings(
            settings.show_buddy,
            settings.follow_cursor,
            settings.drawing_on,
            settings.drawings_visible,
            settings.let_model_see_voxis,
            settings.cursor_speed,
            reduce_motion(),
        );
    }

    let msg_hwnd = match create_tray_message_window() {
        Ok(h) => h,
        Err(e) => {
            eprintln!("Tray window failed: {e}");
            return 1;
        }
    };

    let overlay_host = OverlayHost::new(overlay_shared.clone(), engine.clone()).ok();

    let (bg_tx, bg_rx) = mpsc::channel::<BgMsg>();
    let (session_tx, session_rx) = mpsc::channel::<SessionReq>();

    let tray = TrayIcon::new(msg_hwnd, &engine, &model_rc.borrow().tray_tooltip(), false).ok();

    let speech_pipeline = win::audio::SharedAudioPipeline::new();
    let worker_pipeline = speech_pipeline.clone();

    let runtime = Rc::new(RefCell::new(RuntimeHost {
        engine,
        model: model_rc,
        overlay_shared: overlay_shared.clone(),
        overlay_host,
        tray,
        msg_hwnd,
        win_command_box: None,
        win_onboarding: None,
        win_settings: None,
        win_history: None,
        win_disclosure: None,
        session_tx: session_tx.clone(),
        bg_rx,
        bg_tx: bg_tx.clone(),
        speech_child: Arc::new(Mutex::new(None)),
        pending_after_disclosure: None,
        last_brain_sig: None,
        last_guide_tick: None,
        last_external_hwnd: capture_external_foreground_hwnd(),
        opened_from_hotkey: false,
        speech_pipeline,
        live_state: VoiceLiveTracker::default(),
    }));

    RUNTIME_PTR.with(|p| *p.borrow_mut() = Some(runtime.clone()));
    runtime.borrow().sync_speech_preferences();

    // Start background session + hotkey worker thread
    if let Ok(g) = overlay_shared.lock() {
        g.ui_wake_hwnd
            .store(msg_hwnd.0 as isize, std::sync::atomic::Ordering::Relaxed);
    }
    let worker_overlay = overlay_shared;
    let worker_bg = bg_tx.clone();
    let worker_hwnd = msg_hwnd.0 as isize;
    let initial_hotkeys = settings.companion.hotkey_bindings();
    let worker_thread = thread::spawn(move || {
        run_session_worker(
            session_rx,
            worker_overlay,
            worker_bg,
            worker_hwnd,
            initial_hotkeys,
            worker_pipeline,
        );
    });

    // Startup background probes (non-blocking)
    {
        let mut r = runtime.borrow_mut();
        r.trigger_probe_agents();
        r.trigger_refresh_readiness();
        r.trigger_refresh_audio_and_voices();
        r.trigger_refresh_speech();
        r.trigger_refresh_app_notes();
        let model_needs_probe = settings.model.trim().is_empty()
            || settings.model == "gemini-3.1-flash-lite"
            || settings.model == "gemini-4-neon";
        if model_needs_probe {
            let active_info = provider_by_name(&settings.provider);
            if let Some(acc) = active_info.key_account
                && let Ok(Some(key)) = win::creds::get(acc)
                && !key.trim().is_empty()
            {
                r.trigger_probe_models(settings.provider.clone(), key);
            } else if (settings.provider.eq_ignore_ascii_case("Gemini") || active_info.scripted())
                && let Ok(Some(key)) = win::creds::get("GEMINI_API_KEY")
                && !key.trim().is_empty()
            {
                r.trigger_probe_models("Gemini".into(), key);
            }
        }
        if settings.onboarded {
            r.start_or_reconnect_session();
        }
        if settings.update_daily {
            r.trigger_check_updates();
        }
        if settings.onboarded {
            r.open_command_box(true);
        } else {
            r.open_onboarding();
        }
    }

    unsafe {
        SetTimer(Some(msg_hwnd), RUNTIME_TIMER_ID, 50, None);
    }

    // Standard Win32 message loop
    let mut msg = MSG::default();
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        let _ = KillTimer(Some(msg_hwnd), RUNTIME_TIMER_ID);
    }

    // Clean shutdown
    let _ = runtime.borrow().model.borrow_mut().history.save_if_dirty();
    let _ = session_tx.send(SessionReq::Shutdown);
    let _ = worker_thread.join();
    RUNTIME_PTR.with(|p| *p.borrow_mut() = None);
    unsafe {
        let _ = DestroyWindow(msg_hwnd);
    }
    0
}

struct MutexGuard(Option<HANDLE>);
impl Drop for MutexGuard {
    fn drop(&mut self) {
        if let Some(h) = self.0.take() {
            unsafe {
                let _ = windows::Win32::Foundation::CloseHandle(h);
            }
        }
    }
}

impl RuntimeHost {
    fn notify_ui(&mut self) {
        if let Some(w) = &self.win_command_box {
            let maximized = w.is_maximized();
            if self.model.borrow().main_maximized != maximized {
                self.model.borrow_mut().main_maximized = maximized;
            }
            w.invalidate();
        }
        if let Some(w) = &self.win_onboarding {
            w.invalidate();
        }
        if let Some(w) = &self.win_settings {
            w.invalidate();
        }
        if let Some(w) = &self.win_history {
            w.invalidate();
        }
        if let Some(w) = &self.win_disclosure {
            w.invalidate();
        }
        if let Some(tray) = &mut self.tray {
            let m = self.model.borrow();
            tray.update(&self.engine, &m.tray_tooltip(), m.tray_active());
        }
        if let Ok(mut g) = self.overlay_shared.lock() {
            let m = self.model.borrow();
            g.apply_settings(
                m.settings.show_buddy,
                m.settings.follow_cursor,
                m.settings.drawing_on,
                m.settings.drawings_visible,
                m.settings.let_model_see_voxis,
                m.settings.cursor_speed,
                reduce_motion(),
            );
        }
        if let Some(host) = &mut self.overlay_host {
            host.step();
        }
    }

    fn drain_overlay_events(&mut self) {
        let drained: Vec<_> = match self.overlay_shared.lock() {
            Ok(mut g) => std::mem::take(&mut g.ui_events),
            Err(_) => return,
        };
        if drained.is_empty() {
            return;
        }
        let mut dirty = false;
        let now_ms = now_epoch_ms();
        for ev in drained {
            let effects = {
                let mut m = self.model.borrow_mut();
                apply_overlay_ui_event(&mut m, &mut self.live_state, ev, now_ms)
            };
            if effects.save_memory {
                let _ = self.model.borrow().memory.save();
            }
            if effects.engage_fallback {
                self.engage_voice_live_fallback();
            }
            if effects.stop_task {
                let _ = self.session_tx.send(SessionReq::StopTask);
            }
            if let Some(txt) = effects.insert_answer {
                let _ = self.session_tx.send(SessionReq::InsertAnswer(txt));
            }
            dirty |= effects.dirty;
        }
        if dirty {
            self.notify_ui();
        }
    }

    fn process_bg_messages(&mut self) {
        let msgs: Vec<BgMsg> = std::iter::from_fn(|| self.bg_rx.try_recv().ok()).collect();
        if msgs.is_empty() {
            return;
        }
        let mut dirty = false;
        let mut cmds_to_run = Vec::new();
        for msg in msgs {
            dirty = true;
            match msg {
                BgMsg::StatusChanged(st, note) => {
                    if let ConnectionStatus::Unreachable(ref err) = st {
                        append_session_log("status", err);
                    }
                    apply_status_changed(&mut self.model.borrow_mut(), st, note);
                }
                BgMsg::BrainLog(line) => {
                    append_session_log("brain", &line);
                    let mut m = self.model.borrow_mut();
                    push_bounded_log(&mut m.brain_log_lines, line, 200);
                }
                BgMsg::ClientLog(line) => {
                    append_session_log("client", &line);
                    let mut m = self.model.borrow_mut();
                    push_bounded_log(&mut m.client_log_lines, line, 200);
                }
                BgMsg::BrainEvent(ev) => {
                    self.handle_brain_event(ev);
                }
                BgMsg::YieldForCommands { seq, has_open } => {
                    self.yield_main_window_for_action(has_open);
                    let _ = self.session_tx.send(SessionReq::YieldAck { seq });
                }
                BgMsg::LiveError(err) => {
                    append_session_log("live", &err);
                    let effects = apply_live_error(&mut self.model.borrow_mut(), &self.live_state, &err);
                    if effects.engage_fallback {
                        self.engage_voice_live_fallback();
                    }
                    if effects.clear_overlay_live {
                        self.clear_overlay_live_indicator();
                    }
                }
                BgMsg::Listening(on) => {
                    self.model.borrow_mut().listening = on;
                }
                BgMsg::HotkeyTriggered(action) => match action {
                    HotkeyAction::Open => {
                        self.opened_from_hotkey = true;
                        self.toggle_command_box();
                    }
                    HotkeyAction::Stop => cmds_to_run.push(UiCommand::StopTask),
                    HotkeyAction::Talk => {
                        if !self.model.borrow().listening
                            && let Some(ext) = capture_external_foreground_hwnd()
                        {
                            self.last_external_hwnd = Some(ext);
                            self.opened_from_hotkey = true;
                        }
                        cmds_to_run.push(UiCommand::ToggleListening);
                    }
                    HotkeyAction::ClearDrawings => {
                        if let Ok(mut g) = self.overlay_shared.lock() {
                            g.board.clear(true);
                            g.wake_overlay();
                        }
                    }
                },
                BgMsg::AgentsProbed(map) => {
                    self.model.borrow_mut().agent_accounts = map;
                }
                BgMsg::KeyChecked {
                    account,
                    verdict,
                    saved,
                } => {
                    let effects = apply_key_checked(&mut self.model.borrow_mut(), &account, verdict, saved);
                    if effects.save_settings {
                        let _ = self.model.borrow().settings.save();
                    }
                    if effects.reconnect_brain {
                        cmds_to_run.push(UiCommand::ConnectBrain);
                    }
                    if let Some(prov) = effects.probe_provider
                        && let Ok(Some(key)) = win::creds::get(&account)
                        && !key.trim().is_empty()
                    {
                        self.trigger_probe_models(prov, key);
                    }
                }
                BgMsg::ModelsDetected { provider, result } => {
                    let effects = apply_models_detected(&mut self.model.borrow_mut(), &provider, result);
                    if effects.save_settings {
                        let _ = self.model.borrow().settings.save();
                    }
                    if effects.reconnect_brain {
                        cmds_to_run.push(UiCommand::ConnectBrain);
                    }
                }
                BgMsg::ReadinessChecked(r) => {
                    self.model.borrow_mut().readiness = Some(r);
                }
                BgMsg::SpeechLine { is_status, line } => {
                    let mut m = self.model.borrow_mut();
                    if is_status {
                        m.speech_install.feed_status_line(&line);
                    } else {
                        m.speech_install.feed_install_line(&line);
                    }
                }
                BgMsg::SpeechEnded => {
                    let mut m = self.model.borrow_mut();
                    if let Some(id) = m.speech_install.ended() {
                        m.settings.speech_model = id;
                        m.settings.voice_local = true;
                        let _ = m.settings.save();
                    }
                }
                BgMsg::AudioAndVoices { devices, voices } => {
                    let mut m = self.model.borrow_mut();
                    m.audio_devices = devices;
                    m.voices = voices;
                }
                BgMsg::AppChoices(apps) => {
                    self.model.borrow_mut().app_choices = apps;
                }
                BgMsg::AppNotes(notes, err) => {
                    let mut m = self.model.borrow_mut();
                    m.app_notes = notes;
                    m.notes_error = err;
                }
                BgMsg::UpdateChecked(st) => {
                    apply_update_checked(&mut self.model.borrow_mut(), st);
                }
                BgMsg::UpdateStaged(res) => {
                    apply_update_staged(&mut self.model.borrow_mut(), res);
                }
            }
        }
        for cmd in cmds_to_run {
            self.execute_command(cmd);
        }
        if dirty {
            self.notify_ui();
        }
    }

    fn handle_brain_event(&mut self, ev: BrainEvent) {
        let speaking = self.speech_pipeline.speech.is_speaking();
        let effects = {
            let mut m = self.model.borrow_mut();
            apply_brain_event(
                &mut m,
                &mut self.live_state,
                ev,
                speaking,
                Instant::now(),
                now_epoch_ms(),
            )
        };
        if effects.save_history {
            let _ = self.model.borrow().history.save();
        }
        if let Some(has_open) = effects.yield_for_guide {
            self.yield_main_window_for_action(has_open);
        }
        if effects.engage_fallback {
            self.engage_voice_live_fallback();
        }
        if effects.clear_overlay_live {
            self.clear_overlay_live_indicator();
        }
    }

    fn process_pending_ui_commands(&mut self) {
        let cmds: Vec<UiCommand> = std::mem::take(&mut self.model.borrow_mut().commands);
        for cmd in cmds {
            self.execute_command(cmd);
        }
        if !self.model.borrow().onboarding_open
            && let Some(w) = &self.win_onboarding
            && w.is_visible()
        {
            w.hide();
        }
        if !self.model.borrow().command_box_open
            && let Some(w) = &self.win_command_box
            && w.is_visible()
        {
            w.hide();
        }
        if !self.model.borrow().disclosure_open
            && let Some(w) = &self.win_disclosure
            && w.is_visible()
        {
            w.hide();
        }
    }

    fn execute_command(&mut self, cmd: UiCommand) {
        match cmd {
            UiCommand::ConnectBrain | UiCommand::RetryConnect => {
                self.start_or_reconnect_session();
            }
            UiCommand::Ask { text, replay } => {
                if !self.model.borrow().disclosure_accepted() {
                    self.pending_after_disclosure = Some(UiCommand::Ask { text, replay });
                    self.open_disclosure();
                    return;
                }
                if self.model.borrow().status != ConnectionStatus::Connected {
                    self.start_or_reconnect_session();
                }
                if !replay && self.model.borrow().settings.companion.memory_enabled {
                    let mut m = self.model.borrow_mut();
                    m.memory.record(&text);
                    let _ = m.memory.save();
                }
                let (spoken, yield_first) = {
                    let m = self.model.borrow();
                    (
                        m.settings.voice_on,
                        !replay && m.effective_mode() == Mode::Drive && !text.trim_end().ends_with('?'),
                    )
                };
                if yield_first {
                    let has_open = text.trim_start().to_ascii_lowercase().starts_with("open ");
                    self.yield_main_window_for_action(has_open);
                }
                let _ = self.session_tx.send(SessionReq::Ask {
                    text,
                    replay,
                    spoken,
                    routine_only: false,
                });
            }
            UiCommand::StopTask => {
                self.live_state.stop_all();
                self.speech_pipeline.speech.stop();
                let _ = self.session_tx.send(SessionReq::StopTask);
                self.clear_overlay_live_indicator();
                let mut m = self.model.borrow_mut();
                m.listening = false;
                m.live = false;
                m.mic_level = 0.0;
                m.live_detail = None;
                let now_ms = m.now_ms;
                let cur_id = m.current.take().map(|c| c.id);
                let mut changed = false;
                for row in &mut m.history.tasks {
                    if row.state == "active" || (cur_id.as_deref() == Some(row.id.as_str())) {
                        row.state = "stopped".into();
                        if row.ended_ms.is_none() {
                            row.ended_ms = Some(now_ms);
                        }
                        changed = true;
                    }
                }
                if changed {
                    let _ = m.history.save();
                }
            }
            UiCommand::ToggleListening => {
                let on = !self.model.borrow().listening;
                if on && !self.model.borrow().disclosure_accepted() {
                    self.pending_after_disclosure = Some(UiCommand::ToggleListening);
                    self.open_disclosure();
                    return;
                }
                if on && self.model.borrow().status != ConnectionStatus::Connected {
                    self.start_or_reconnect_session();
                }
                if !on {
                    self.live_state.reset_listening_capture();
                }
                {
                    let mut m = self.model.borrow_mut();
                    m.listening = on;
                    if !on {
                        m.mic_level = 0.0;
                    }
                }
                let _ = self
                    .session_tx
                    .send(if on { SessionReq::BeginTalk } else { SessionReq::EndTalk });
            }
            UiCommand::SetLive(on) => {
                self.live_state.live_wanted = on;
                if !on {
                    let was_rec = self.live_state.voice_live_recording;
                    self.clear_voice_live_state();
                    self.clear_overlay_live_indicator();
                    if was_rec {
                        let _ = self.session_tx.send(SessionReq::EndTalk);
                    }
                    let (lp, speak) = {
                        let mut m = self.model.borrow_mut();
                        m.live = false;
                        m.pending_disclosure_live = false;
                        m.listening = false;
                        m.mic_level = 0.0;
                        m.live_detail = None;
                        (m.settings.live_provider.clone(), m.settings.voice_on)
                    };
                    let _ = self.session_tx.send(SessionReq::SetLive {
                        on: false,
                        provider: lp,
                        speak,
                    });
                    // Drop unnecessary cloud keys (e.g. Live Gemini key on an OpenAI session).
                    let desired = self.desired_brain_sig();
                    if self.model.borrow().status == ConnectionStatus::Connected
                        && self.last_brain_sig.as_ref().is_some_and(|prev| prev.3 != desired.3)
                    {
                        self.start_or_reconnect_session();
                    }
                    return;
                }
                self.live_state.voice_live_speech_streak = 0;
                self.model.borrow_mut().pending_disclosure_live = true;
                if !self.model.borrow().disclosure_accepted() {
                    self.pending_after_disclosure = Some(UiCommand::SetLive(true));
                    self.open_disclosure();
                    return;
                }
                let (lp, speak) = {
                    let mut m = self.model.borrow_mut();
                    m.pending_disclosure_live = false;
                    if m.settings.voice_local && m.settings.speech_model.trim().is_empty() {
                        m.settings.voice_local = false;
                        let _ = m.settings.save();
                    }
                    m.live = true;
                    m.live_detail = Some("Starting Live...".into());
                    m.answer_is_problem = false;
                    (m.settings.live_provider.clone(), m.settings.voice_on)
                };
                let desired = self.desired_brain_sig();
                let need_reconnect = self.model.borrow().status != ConnectionStatus::Connected
                    || self.last_brain_sig.as_ref() != Some(&desired);
                if need_reconnect {
                    self.start_or_reconnect_session();
                }
                let _ = self.session_tx.send(SessionReq::SetLive {
                    on: true,
                    provider: lp,
                    speak,
                });
            }
            UiCommand::SetMode(mode) => {
                {
                    let mut m = self.model.borrow_mut();
                    m.settings.mode = mode;
                    let _ = m.settings.save();
                }
                if self.model.borrow().status == ConnectionStatus::Connected {
                    self.start_or_reconnect_session();
                }
            }
            UiCommand::EnableDrive => {
                {
                    let mut m = self.model.borrow_mut();
                    m.settings.drive_consent = true;
                    m.settings.mode = Mode::Drive;
                    m.drive_consent_prompt = false;
                    let _ = m.settings.save();
                }
                if self.model.borrow().status == ConnectionStatus::Connected {
                    self.start_or_reconnect_session();
                }
            }
            UiCommand::DismissDrivePrompt => {
                self.model.borrow_mut().drive_consent_prompt = false;
            }
            UiCommand::AcceptModelOffer => {
                let offer = self.model.borrow().model_offer();
                if let Some(o) = offer
                    && let Some(prov) = o.provider
                {
                    self.execute_command(UiCommand::ChooseProvider(prov));
                } else {
                    self.open_settings(Some(SettingsTab::Models));
                }
            }
            UiCommand::CopyAnswer => {
                let mut m = self.model.borrow_mut();
                if let Some(ans) = m.answer.clone() {
                    m.answer_note = Some(if clipboard_set_text(&ans) {
                        "Copied".into()
                    } else {
                        "Copy failed".into()
                    });
                }
            }
            UiCommand::InsertAnswer => {
                if let Some(ans) = self.model.borrow().answer.clone() {
                    restore_external_foreground_hwnd(self.last_external_hwnd);
                    let _ = self.session_tx.send(SessionReq::InsertAnswer(ans));
                }
            }
            UiCommand::CopyDiagnosticReport => {
                let mut m = self.model.borrow_mut();
                let rep = m.diagnostic_report();
                let ok = clipboard_set_text(&rep);
                let note = if ok { "Copied report" } else { "Copy failed" };
                m.answer_note = Some(note.into());
                m.settings_report_note = Some(note.into());
            }
            UiCommand::DismissAnswer => {
                let mut m = self.model.borrow_mut();
                m.answer = None;
                m.answer_note = None;
            }
            UiCommand::SaveSettings => {
                let m = self.model.borrow();
                let _ = m.settings.save();
                drop(m);
                self.reconnect_if_session_changed();
            }
            UiCommand::SetLaunchAtLogin(enable) => {
                let mut m = self.model.borrow_mut();
                if let Ok(exe) = std::env::current_exe() {
                    match LaunchAtLogin::set(enable, &exe) {
                        Ok(()) => {
                            m.launch_at_login = LaunchAtLogin::is_on();
                            m.launch_note = None;
                        }
                        Err(e) => m.launch_note = Some(e),
                    }
                }
            }
            UiCommand::RunOnboarding => {
                {
                    let mut m = self.model.borrow_mut();
                    m.onboarding = OnboardingFlow::new(OnboardingStep::Agent);
                    m.settings.onboarded = false;
                    m.settings.onboarding_step = Some(OnboardingStep::Agent.key().into());
                    let _ = m.settings.save();
                }
                self.open_onboarding();
            }
            UiCommand::OpenSettings(tab) => {
                self.open_settings(tab);
            }
            UiCommand::OpenHistory => {
                self.open_history();
            }
            UiCommand::OpenDisclosure => {
                self.open_disclosure();
            }
            UiCommand::OpenCommandBox => {
                self.opened_from_hotkey = false;
                self.open_command_box(true);
            }
            UiCommand::ToggleMaximize => {
                if let Some(w) = &self.win_command_box {
                    w.toggle_maximize();
                    self.model.borrow_mut().main_maximized = w.is_maximized();
                }
            }
            UiCommand::SpeakAnswer => {
                if let Some(ans) = self.model.borrow().answer.clone() {
                    self.sync_speech_preferences();
                    self.speech_pipeline.speech.speak_immediate(&ans);
                }
            }
            UiCommand::AcceptDisclosure => {
                let effects = {
                    let mut m = self.model.borrow_mut();
                    apply_disclosure_choice(&mut m, &mut self.pending_after_disclosure, true)
                };
                if effects.save_settings {
                    let _ = self.model.borrow().settings.save();
                }
                if let Some(pending) = effects.resume_command {
                    self.execute_command(pending);
                }
            }
            UiCommand::DismissDisclosure => {
                let _ =
                    apply_disclosure_choice(&mut self.model.borrow_mut(), &mut self.pending_after_disclosure, false);
            }
            UiCommand::SetCaptureMode(cm) => {
                {
                    let mut m = self.model.borrow_mut();
                    m.settings.capture_mode = cm;
                    let _ = m.settings.save();
                }
                if self.model.borrow().status == ConnectionStatus::Connected {
                    self.start_or_reconnect_session();
                }
            }
            UiCommand::SetCaptureDisplay(disp) => {
                {
                    let mut m = self.model.borrow_mut();
                    m.settings.capture_display = disp.filter(|&d| d >= 1);
                    let _ = m.settings.save();
                }
                if self.model.borrow().status == ConnectionStatus::Connected {
                    self.start_or_reconnect_session();
                }
            }
            UiCommand::SetPrivateApp(app) => {
                {
                    let mut m = self.model.borrow_mut();
                    m.settings.private_app = app;
                    let _ = m.settings.save();
                }
                if self.model.borrow().status == ConnectionStatus::Connected {
                    self.start_or_reconnect_session();
                }
            }
            UiCommand::ChooseProvider(prov) => {
                {
                    let mut m = self.model.borrow_mut();
                    m.settings.provider = prov.clone();
                    let next_m = ModelChoice::preselected_model(&prov, &ModelPicks::shared());
                    m.settings.model = next_m.clone();
                    m.settings.provider_picked_for_me = false;
                    m.settings_model_field.set_text(&next_m);
                    let _ = m.settings.save();
                }
                if self.model.borrow().status == ConnectionStatus::Connected {
                    self.start_or_reconnect_session();
                }
            }
            UiCommand::AcceptFirstLook => {
                let mut m = self.model.borrow_mut();
                m.first_look = FirstLookPhase::Done { ms: Some(12) };
            }
            UiCommand::RunDemo => {
                if !self.model.borrow().disclosure_accepted() {
                    self.pending_after_disclosure = Some(UiCommand::RunDemo);
                    self.open_disclosure();
                    return;
                }
                self.model.borrow_mut().demo = DemoPhase::Running;
                if self.model.borrow().status != ConnectionStatus::Connected {
                    self.start_or_reconnect_session();
                }
                let _ = self.session_tx.send(SessionReq::Ask {
                    text: "Show what you see on screen and list safe next actions.".into(),
                    replay: true,
                    spoken: false,
                    routine_only: false,
                });
            }
            UiCommand::RunInstantDemo => {
                self.model.borrow_mut().demo = DemoPhase::Done {
                    planned: 1,
                    said: Some("Planned scroll down safely without clicking.".into()),
                };
            }
            UiCommand::StartPracticeGuide => {
                self.model.borrow_mut().guide = GuidePhase::Running { step: 0, elapsed_ms: 0 };
                self.last_guide_tick = Some(Instant::now());
            }
            UiCommand::BeginAgentSignIn(cli) => {
                if let Some(exe) = super::store::find_cli_executable(cli) {
                    let arg = match cli {
                        AgentCli::Codex => "login",
                        AgentCli::Claude => "auth login",
                        AgentCli::Antigravity => "login",
                    };
                    let _ = Command::new(exe).args(arg.split_whitespace()).spawn();
                }
            }
            UiCommand::ProbeAgents => self.trigger_probe_agents(),
            UiCommand::CheckAndSaveKey {
                account,
                provider,
                value,
            } => {
                let tx = self.bg_tx.clone();
                let hwnd = self.msg_hwnd.0 as isize;
                thread::spawn(move || {
                    let verdict = check_api_key_http(&provider, &value);
                    let mut saved = false;
                    if verdict.saves() {
                        saved = win::creds::set(&account, &value).is_ok();
                    }
                    let _ = tx.send(BgMsg::KeyChecked {
                        account,
                        verdict,
                        saved,
                    });
                    wake_hwnd(hwnd);
                });
            }
            UiCommand::DeleteKey(account) => {
                if win::creds::delete(&account).is_ok() {
                    {
                        let mut m = self.model.borrow_mut();
                        m.saved_keys.remove(&account);
                        m.settings_key_check = KeyCheckPhase::Idle;
                    }
                    self.reconnect_if_session_changed();
                }
            }
            UiCommand::RefreshReadiness => self.trigger_refresh_readiness(),
            UiCommand::OpenWindowsSettings(uri) => open_shell_uri(uri),
            UiCommand::RefreshSpeechModels => self.trigger_refresh_speech(),
            UiCommand::InstallSpeechModel(id) => self.trigger_install_speech(id),
            UiCommand::RemoveSpeechModel(id) => self.trigger_remove_speech(id),
            UiCommand::CancelSpeechInstall => {
                if let Ok(mut guard) = self.speech_child.lock()
                    && let Some(mut c) = guard.take()
                {
                    let _ = c.kill();
                }
                self.model.borrow_mut().speech_install.cancel();
            }
            UiCommand::SelectSpeechModel(id) => {
                {
                    let mut m = self.model.borrow_mut();
                    m.settings.speech_model = id.clone();
                    m.settings.voice_local = !id.is_empty();
                    let _ = m.settings.save();
                }
                self.reconnect_if_session_changed();
            }
            UiCommand::PlayTestReply => {
                self.sync_speech_preferences();
                let s = self.model.borrow().settings.clone();
                if s.voice_engine == VoiceEngine::OpenAI {
                    let key = win::creds::get("OPENAI_API_KEY").ok().flatten();
                    self.speech_pipeline.speech.set_openai_key(key);
                } else {
                    self.speech_pipeline.speech.set_openai_key(None);
                }
                self.speech_pipeline
                    .speech
                    .speak_immediate("Voxis voice output is ready on this PC.");
            }
            UiCommand::RefreshAudioAndVoices => self.trigger_refresh_audio_and_voices(),
            UiCommand::AddAppNote { app, note } => self.trigger_app_note_cmd(vec!["add".into(), app, note]),
            UiCommand::RemoveAppNotes { app } => self.trigger_app_note_cmd(vec!["remove".into(), app]),
            UiCommand::ClearMemory => {
                let mut m = self.model.borrow_mut();
                let _ = m.memory.clear();
                let _ = self.session_tx.send(SessionReq::UpdateMemory(String::new()));
            }
            UiCommand::ClearHistory => {
                let mut m = self.model.borrow_mut();
                let _ = m.history.clear();
                m.history_selection = None;
            }
            UiCommand::StartRecordingShortcut(slot) => {
                self.model.borrow_mut().recording_shortcut = Some(slot);
            }
            UiCommand::ResetShortcuts => {
                let mut m = self.model.borrow_mut();
                m.settings.companion = CompanionSettings {
                    microphone_uid: m.settings.companion.microphone_uid.clone(),
                    memory_enabled: m.settings.companion.memory_enabled,
                    ..CompanionSettings::default()
                };
                let _ = m.settings.save();
                let bindings = m.settings.companion.hotkey_bindings();
                let _ = self.session_tx.send(SessionReq::UpdateHotkeys(bindings));
            }
            UiCommand::ApplyHotkeyBindings => {
                let bindings = self.model.borrow().settings.companion.hotkey_bindings();
                let _ = self.session_tx.send(SessionReq::UpdateHotkeys(bindings));
            }
            UiCommand::SetDrawingsVisible(vis) => {
                {
                    let mut m = self.model.borrow_mut();
                    m.settings.drawings_visible = vis;
                    let _ = m.settings.save();
                }
                let _ = self.session_tx.send(SessionReq::SetDrawingsVisible(vis));
            }
            UiCommand::ReplayHistoryTask(id) => {
                let title = self
                    .model
                    .borrow()
                    .history
                    .tasks
                    .iter()
                    .find(|t| t.id == id)
                    .map(|t| t.title.clone());
                if let Some(q) = title {
                    self.execute_command(UiCommand::SetMode(Mode::DryRun));
                    self.execute_command(UiCommand::Ask { text: q, replay: true });
                }
            }
            UiCommand::CopyHistoryTsv(id) => {
                if let Some(t) = self.model.borrow().history.tasks.iter().find(|t| t.id == id) {
                    let _ = clipboard_set_text(&t.to_tsv());
                }
            }
            UiCommand::CheckForUpdates => self.trigger_check_updates(),
            UiCommand::DownloadAndStageUpdate => self.trigger_download_and_stage_update(),
            UiCommand::OpenExternalUrl(url) => open_shell_uri(&url),
            UiCommand::AutoDetectModels => {
                let (prov, draft_key) = {
                    let m = self.model.borrow();
                    (
                        m.settings.provider.clone(),
                        m.settings_key_field.text.trim().to_string(),
                    )
                };
                let info = provider_by_name(&prov);
                if let Some(acc) = info.key_account {
                    let key = win::creds::get(acc)
                        .ok()
                        .flatten()
                        .filter(|k| !k.trim().is_empty())
                        .unwrap_or(draft_key);
                    if key.trim().is_empty() {
                        self.model.borrow_mut().model_probe_note =
                            Some(format!("Save a {} key first to auto-detect models.", info.name));
                    } else {
                        self.trigger_probe_models(prov, key);
                    }
                } else {
                    self.trigger_probe_models(prov, String::new());
                }
            }
            UiCommand::SelectDetectedModel(model_id) => {
                let reconnect = {
                    let mut m = self.model.borrow_mut();
                    m.settings.model = model_id.clone();
                    m.settings_model_field.set_text(&model_id);
                    let _ = m.settings.save();
                    m.status == ConnectionStatus::Connected
                };
                if reconnect {
                    self.start_or_reconnect_session();
                }
            }
            UiCommand::QuitApp => unsafe {
                PostQuitMessage(0);
            },
        }
    }

    fn sync_speech_preferences(&self) {
        let s = self.model.borrow().settings.clone();
        let use_openai = s.voice_engine == VoiceEngine::OpenAI;
        if use_openai {
            let key = win::creds::get("OPENAI_API_KEY").ok().flatten();
            self.speech_pipeline.speech.set_openai_key(key);
        } else {
            self.speech_pipeline.speech.set_openai_key(None);
        }
        self.speech_pipeline
            .speech
            .set_preferences(s.voice_on, use_openai, &s.voice_name, s.voice_rate);
    }

    fn desired_brain_sig(&self) -> BrainSig {
        let m = self.model.borrow();
        let live_active = m.live || m.pending_disclosure_live;
        let grounder = m.active_cloud_grounder().map(str::to_string);
        let keys = brain_keys_for_settings(&m.settings, live_active, grounder.as_deref(), |acc| {
            win::creds::get(acc).ok().flatten()
        });
        let spec = provider_spec(&m.settings.provider, &m.settings.model);
        let stt = resolve_stt_spec(&m.settings, &keys);
        (spec, stt, grounder, keys)
    }

    fn reconnect_if_session_changed(&mut self) {
        self.sync_speech_preferences();
        if self.model.borrow().live && self.model.borrow().voice_stays_local() {
            self.execute_command(UiCommand::SetLive(false));
        }
        let active = self.model.borrow().status == ConnectionStatus::Connected || self.last_brain_sig.is_some();
        if !active {
            return;
        }
        let needs_consent = !self.model.borrow().disclosure_accepted();
        let sig_changed = self.last_brain_sig.as_ref() != Some(&self.desired_brain_sig());
        if needs_consent || sig_changed {
            self.start_or_reconnect_session();
        }
    }

    fn start_or_reconnect_session(&mut self) {
        self.sync_speech_preferences();
        if !self.model.borrow().disclosure_accepted() {
            self.open_disclosure();
            return;
        }
        let (spec, stt, grounder, keys) = self.desired_brain_sig();
        let m = self.model.borrow();
        let params = SessionParams {
            settings: m.settings.clone(),
            brain_url: m.settings.brain_url.clone(),
            auto_start_brain: m.settings.auto_start_brain,
            provider: m.settings.provider.clone(),
            model: m.settings.model.clone(),
            mode: m.effective_mode(),
            drive_consent: m.settings.drive_consent,
            confirm_risky: m.settings.confirm_risky,
            capture_mode: m.settings.capture_mode,
            capture_display: m.settings.capture_display,
            private_app: m.settings.private_app.clone(),
            draw_enabled: m.settings.drawing_on,
            draw_visible: m.settings.drawings_visible,
            voice_out: m.settings.voice_on,
            grounder: grounder.clone(),
            keys: keys.clone(),
            memory_context: if m.settings.companion.memory_enabled {
                m.memory.context()
            } else {
                String::new()
            },
        };
        drop(m);
        self.last_brain_sig = Some((spec, stt, grounder, keys));
        let _ = self.session_tx.send(SessionReq::StartOrReconnect(Box::new(params)));
    }

    fn open_command_box(&mut self, activate: bool) {
        if let Some(ext) = capture_external_foreground_hwnd() {
            self.last_external_hwnd = Some(ext);
        }
        let was_created = self.win_command_box.is_some();
        if !was_created {
            let model_p = self.model.clone();
            let model_e = self.model.clone();
            if let Ok(w) = UiWindow::create(
                self.engine.clone(),
                "Voxis",
                COMMAND_BOX_WIDTH,
                COMMAND_BOX_HEIGHT,
                WindowChrome::MainApp,
                true,
                Box::new(move |p, pal, hits, w, h, inter| {
                    paint_command_box(p, pal, hits, &model_p.borrow(), w, h, inter);
                }),
                Box::new(move |ev| handle_command_box_event(&mut model_e.borrow_mut(), &ev)),
            ) {
                w.set_capture_excluded(!self.model.borrow().settings.let_model_see_voxis);
                self.win_command_box = Some(w);
            }
        }
        if let Some(w) = &self.win_command_box {
            let was_visible = w.is_visible();
            self.model.borrow_mut().command_box_open = true;
            w.set_capture_excluded(!self.model.borrow().settings.let_model_see_voxis);
            let iconic = unsafe { IsIconic(w.hwnd()).as_bool() };
            if iconic {
                unsafe {
                    let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindow(w.hwnd(), SW_RESTORE);
                }
            }
            if !was_created || !was_visible {
                if !w.is_maximized() {
                    w.show_centered();
                } else {
                    unsafe {
                        let _ = AllowSetForegroundWindow(ASFW_ANY);
                        let _ = SetForegroundWindow(w.hwnd());
                    }
                    w.invalidate();
                }
            } else if activate {
                unsafe {
                    let _ = AllowSetForegroundWindow(ASFW_ANY);
                    let _ = SetForegroundWindow(w.hwnd());
                }
                w.invalidate();
            }
            self.model.borrow_mut().main_maximized = w.is_maximized();
        }
    }

    fn toggle_command_box(&mut self) {
        let vis = self.win_command_box.as_ref().is_some_and(|w| w.is_visible());
        let iconic = self
            .win_command_box
            .as_ref()
            .is_some_and(|w| unsafe { IsIconic(w.hwnd()).as_bool() });
        if vis && !iconic {
            self.model.borrow_mut().command_box_open = false;
            self.opened_from_hotkey = false;
            if let Some(w) = &self.win_command_box {
                w.hide();
            }
        } else {
            self.open_command_box(true);
        }
    }

    fn yield_main_window_for_action(&mut self, has_open: bool) {
        if let Some(w) = &self.win_command_box
            && w.is_visible()
        {
            if self.opened_from_hotkey {
                self.model.borrow_mut().command_box_open = false;
                w.hide();
            } else if !unsafe { IsIconic(w.hwnd()) }.as_bool() {
                unsafe {
                    let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindow(w.hwnd(), SW_MINIMIZE);
                }
            }
        }
        // If another Voxis dialog currently owns foreground, minimize it so Drive/Live keys never hit self.
        let fg = unsafe { GetForegroundWindow() };
        for w in [
            &self.win_onboarding,
            &self.win_settings,
            &self.win_history,
            &self.win_disclosure,
        ]
        .into_iter()
        .flatten()
        {
            if w.hwnd() == fg && !unsafe { IsIconic(w.hwnd()) }.as_bool() {
                unsafe {
                    let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindow(w.hwnd(), SW_MINIMIZE);
                }
            }
        }
        if !has_open && is_self_foreground() {
            restore_external_foreground_hwnd(self.last_external_hwnd);
        } else {
            wait_until_not_self_foreground(Duration::from_millis(30));
        }
        self.opened_from_hotkey = false;
    }

    fn open_onboarding(&mut self) {
        self.trigger_probe_agents();
        self.trigger_refresh_readiness();
        self.trigger_refresh_speech();
        self.trigger_refresh_apps();
        if self.win_onboarding.is_none() {
            let model_p = self.model.clone();
            let model_e = self.model.clone();
            if let Ok(w) = UiWindow::create(
                self.engine.clone(),
                "Welcome to Voxis",
                ONBOARDING_WIDTH,
                ONBOARDING_HEIGHT,
                WindowChrome::StandardTool,
                true,
                Box::new(move |p, pal, hits, w, h, inter| {
                    paint_onboarding(p, pal, hits, &model_p.borrow(), w, h, inter);
                }),
                Box::new(move |ev| handle_onboarding_event(&mut model_e.borrow_mut(), &ev)),
            ) {
                self.win_onboarding = Some(w);
            }
        }
        self.model.borrow_mut().onboarding_open = true;
        if let Some(w) = &self.win_onboarding {
            w.show_centered();
        }
    }

    fn open_settings(&mut self, tab: Option<SettingsTab>) {
        if let Some(t) = tab {
            self.model.borrow_mut().settings_tab = t;
        }
        self.trigger_refresh_apps();
        self.trigger_refresh_audio_and_voices();
        self.trigger_refresh_readiness();
        self.trigger_refresh_speech();
        self.trigger_refresh_app_notes();
        if self.win_settings.is_none() {
            let model_p = self.model.clone();
            let model_e = self.model.clone();
            if let Ok(w) = UiWindow::create(
                self.engine.clone(),
                "Voxis Settings",
                SETTINGS_WIDTH,
                SETTINGS_HEIGHT,
                WindowChrome::StandardTool,
                true,
                Box::new(move |p, pal, hits, w, h, inter| {
                    paint_settings(p, pal, hits, &model_p.borrow(), w, h, inter);
                }),
                Box::new(move |ev| handle_settings_event(&mut model_e.borrow_mut(), &ev)),
            ) {
                self.win_settings = Some(w);
            }
        }
        self.model.borrow_mut().settings_open = true;
        if let Some(w) = &self.win_settings {
            w.show_centered();
        }
    }

    fn open_history(&mut self) {
        if self.win_history.is_none() {
            let model_p = self.model.clone();
            let model_e = self.model.clone();
            if let Ok(w) = UiWindow::create(
                self.engine.clone(),
                "Voxis History",
                HISTORY_WIDTH,
                HISTORY_HEIGHT,
                WindowChrome::StandardTool,
                true,
                Box::new(move |p, pal, hits, w, h, inter| {
                    paint_history(p, pal, hits, &model_p.borrow(), w, h, inter);
                }),
                Box::new(move |ev| handle_history_event(&mut model_e.borrow_mut(), &ev)),
            ) {
                self.win_history = Some(w);
            }
        }
        self.model.borrow_mut().history_open = true;
        if let Some(w) = &self.win_history {
            w.show_centered();
        }
    }

    fn open_disclosure(&mut self) {
        if self.win_disclosure.is_none() {
            let model_p = self.model.clone();
            let model_e = self.model.clone();
            if let Ok(w) = UiWindow::create(
                self.engine.clone(),
                "Before Voxis starts",
                DISCLOSURE_WIDTH,
                DISCLOSURE_HEIGHT,
                WindowChrome::StandardTool,
                true,
                Box::new(move |p, pal, hits, w, h, _inter| {
                    paint_disclosure_dialog(p, pal, hits, &model_p.borrow(), w, h);
                }),
                Box::new(move |ev| handle_disclosure_event(&mut model_e.borrow_mut(), &ev)),
            ) {
                self.win_disclosure = Some(w);
            }
        }
        self.model.borrow_mut().disclosure_open = true;
        if let Some(w) = &self.win_disclosure {
            w.show_centered();
        }
    }

    fn clear_overlay_live_indicator(&mut self) {
        if let Ok(mut g) = self.overlay_shared.lock() {
            let t = g.now();
            g.buddy.set_state(BuddyState::Idle, Some(String::new()), t);
            g.buddy.bubble = None;
            g.buddy.flight = None;
            g.buddy.ripple = None;
            g.wake_overlay();
        }
        if let Some(host) = &mut self.overlay_host {
            host.step();
        }
    }

    fn clear_voice_live_state(&mut self) {
        self.live_state.clear_fallback();
    }

    fn engage_voice_live_fallback(&mut self) {
        let engaged = {
            let mut m = self.model.borrow_mut();
            self.live_state.engage_fallback(&mut m)
        };
        if engaged {
            let _ = self.tick_voice_live_loop();
        }
    }

    fn tick_voice_live_loop(&mut self) -> bool {
        let speaking = self.speech_pipeline.speech.is_speaking();
        let outcome = {
            let mut m = self.model.borrow_mut();
            self.live_state.step_vad(&mut m, speaking, Instant::now(), || {
                self.speech_pipeline.mic_level_rms()
            })
        };
        if outcome.begin_talk {
            let _ = self.session_tx.send(SessionReq::BeginTalk);
        }
        if outcome.end_talk {
            let _ = self.session_tx.send(SessionReq::EndTalk);
        }
        let (live_on, listening_on, mic_lv, speaking_changed, win_open) = {
            let mut m = self.model.borrow_mut();
            let sp_changed = m.voice_speaking != speaking;
            m.voice_speaking = speaking;
            (m.live, m.listening, m.mic_level as f32, sp_changed, m.command_box_open)
        };
        let active = live_on || listening_on || speaking;
        let level = if listening_on || live_on {
            self.speech_pipeline.mic_level_rms().max(mic_lv)
        } else {
            0.0
        };
        if active {
            self.model.borrow_mut().push_mic_sample(level);
        } else if speaking_changed {
            self.model.borrow_mut().mic_history = [0.0; 16];
        }
        sync_voice_bar_overlay(&self.overlay_shared, live_on, listening_on, speaking, level);
        outcome.dirty || speaking_changed || (active && win_open)
    }

    fn trigger_probe_models(&mut self, provider: String, key: String) {
        {
            let mut m = self.model.borrow_mut();
            m.probing_models = true;
            m.model_probe_note = Some(format!("Auto-detecting best {provider} model..."));
        }
        let tx = self.bg_tx.clone();
        let hwnd = self.msg_hwnd.0 as isize;
        thread::spawn(move || {
            let result = probe_provider_models_http(&provider, &key);
            let _ = tx.send(BgMsg::ModelsDetected { provider, result });
            wake_hwnd(hwnd);
        });
    }

    fn trigger_probe_agents(&self) {
        let tx = self.bg_tx.clone();
        let hwnd = self.msg_hwnd.0 as isize;
        thread::spawn(move || {
            let map = probe_agent_accounts();
            let _ = tx.send(BgMsg::AgentsProbed(map));
            wake_hwnd(hwnd);
        });
    }

    fn trigger_refresh_readiness(&self) {
        let tx = self.bg_tx.clone();
        let hwnd = self.msg_hwnd.0 as isize;
        thread::spawn(move || {
            let r = win::readiness::check_readiness();
            let _ = tx.send(BgMsg::ReadinessChecked(r));
            wake_hwnd(hwnd);
        });
    }

    fn trigger_refresh_audio_and_voices(&self) {
        let tx = self.bg_tx.clone();
        let hwnd = self.msg_hwnd.0 as isize;
        thread::spawn(move || {
            let devices = win::audio::list_capture_devices();
            let sp = crate::win::speech::WinSpeech::new(Arc::new(|_| {}), Arc::new(|| {}));
            let voices = sp.list_voices().unwrap_or_default();
            let _ = tx.send(BgMsg::AudioAndVoices { devices, voices });
            wake_hwnd(hwnd);
        });
    }

    fn trigger_refresh_apps(&self) {
        let tx = self.bg_tx.clone();
        let hwnd = self.msg_hwnd.0 as isize;
        thread::spawn(move || {
            let mut names = Vec::new();
            for (_hw, info) in crate::winlist::window_infos(&win::probe::raw_windows(), &win::probe::start_time) {
                if let Some(p) = win::probe::image_path(info.owner.pid)
                    && let Some(stem) = Path::new(&p).file_stem().and_then(|s| s.to_str())
                    && !stem.is_empty()
                    && !names.contains(&stem.to_string())
                {
                    names.push(stem.to_string());
                }
            }
            names.sort();
            let _ = tx.send(BgMsg::AppChoices(names));
            wake_hwnd(hwnd);
        });
    }

    fn trigger_refresh_speech(&self) {
        let Some(python) = find_python_exe() else {
            return;
        };
        let tx = self.bg_tx.clone();
        let hwnd = self.msg_hwnd.0 as isize;
        thread::spawn(move || {
            let mut cmd = Command::new(python);
            cmd.args(["-I", "-B", "-m", "voxis.cli", "speech-model", "status"]);
            cmd.creation_flags(CREATE_NO_WINDOW);
            if let Ok(out) = cmd.output() {
                for line in String::from_utf8_lossy(&out.stdout).lines() {
                    let _ = tx.send(BgMsg::SpeechLine {
                        is_status: true,
                        line: line.to_string(),
                    });
                }
                wake_hwnd(hwnd);
            }
        });
    }

    fn trigger_install_speech(&mut self, id: String) {
        let Some(python) = find_python_exe() else {
            return;
        };
        if !self.model.borrow_mut().speech_install.begin(&id) {
            return;
        }
        let tx = self.bg_tx.clone();
        let hwnd = self.msg_hwnd.0 as isize;
        let holder = self.speech_child.clone();
        thread::spawn(move || {
            let mut cmd = Command::new(python);
            cmd.args(["-I", "-B", "-m", "voxis.cli", "speech-model", "install", &id])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .creation_flags(CREATE_NO_WINDOW);
            if let Ok(mut child) = cmd.spawn() {
                let stdout = child.stdout.take();
                *holder.lock().unwrap_or_else(|e| e.into_inner()) = Some(child);
                if let Some(out) = stdout {
                    use std::io::BufRead;
                    for line in std::io::BufReader::new(out).lines().map_while(Result::ok) {
                        let _ = tx.send(BgMsg::SpeechLine { is_status: false, line });
                        wake_hwnd(hwnd);
                    }
                }
                if let Some(mut c) = holder.lock().unwrap_or_else(|e| e.into_inner()).take() {
                    let _ = c.wait();
                }
            }
            let _ = tx.send(BgMsg::SpeechEnded);
            wake_hwnd(hwnd);
        });
    }

    fn trigger_remove_speech(&mut self, id: String) {
        let Some(python) = find_python_exe() else {
            return;
        };
        let tx = self.bg_tx.clone();
        let hwnd = self.msg_hwnd.0 as isize;
        thread::spawn(move || {
            let mut cmd = Command::new(python);
            cmd.args(["-I", "-B", "-m", "voxis.cli", "speech-model", "remove", &id])
                .creation_flags(CREATE_NO_WINDOW);
            if cmd.output().is_ok_and(|o| o.status.success()) {
                let _ = tx.send(BgMsg::SpeechLine {
                    is_status: true,
                    line: format!("{id} missing"),
                });
                wake_hwnd(hwnd);
            }
        });
    }

    fn trigger_refresh_app_notes(&self) {
        self.trigger_app_note_cmd(vec!["list".into()]);
    }

    fn trigger_app_note_cmd(&self, mut args: Vec<String>) {
        let Some(python) = find_python_exe() else {
            return;
        };
        let tx = self.bg_tx.clone();
        let hwnd = self.msg_hwnd.0 as isize;
        thread::spawn(move || {
            let mut full = vec![
                "-I".into(),
                "-B".into(),
                "-m".into(),
                "voxis.cli".into(),
                "notes".into(),
                "--json".into(),
            ];
            full.append(&mut args);
            let mut cmd = Command::new(python);
            cmd.args(&full).creation_flags(CREATE_NO_WINDOW);
            if let Ok(out) = cmd.output() {
                let raw = String::from_utf8_lossy(&out.stdout);
                let mut pairs = Vec::new();
                if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&raw) {
                    if let Some(Value::Object(notes_map)) = map.get("notes") {
                        for (app, v) in notes_map {
                            if let Some(arr) = v.as_array() {
                                for item in arr {
                                    if let Some(s) = item.as_str() {
                                        pairs.push((app.clone(), s.to_string()));
                                    }
                                }
                            } else if let Some(s) = v.as_str() {
                                pairs.push((app.clone(), s.to_string()));
                            }
                        }
                    }
                }
                let _ = tx.send(BgMsg::AppNotes(pairs, None));
                wake_hwnd(hwnd);
            }
        });
    }

    fn trigger_check_updates(&mut self) {
        {
            let mut m = self.model.borrow_mut();
            m.update.checking = true;
            m.update.menu_title = "Checking for updates...".into();
        }
        let Some(python) = find_python_exe() else {
            self.model.borrow_mut().update.checking = false;
            return;
        };
        let tx = self.bg_tx.clone();
        let hwnd = self.msg_hwnd.0 as isize;
        thread::spawn(move || {
            let st = match win::updater::check_for_updates(&python, Some(APP_VERSION)) {
                Ok(s) => s,
                Err(e) => CheckStatus::Error(e),
            };
            let _ = tx.send(BgMsg::UpdateChecked(st));
            wake_hwnd(hwnd);
        });
    }

    fn trigger_download_and_stage_update(&mut self) {
        if self.model.borrow().update.checking {
            return;
        }
        {
            let mut m = self.model.borrow_mut();
            m.update.checking = true;
            m.update.staged_path = None;
            m.update.menu_title = "Downloading update...".into();
            m.update.status_line = "Downloading and verifying update...".into();
        }
        let Some(python) = find_python_exe() else {
            let mut m = self.model.borrow_mut();
            m.update.checking = false;
            m.update.status_line = "updater: Python interpreter unavailable".into();
            return;
        };
        let Some(staging_dir) = win::updater::default_staging_dir() else {
            let mut m = self.model.borrow_mut();
            m.update.checking = false;
            m.update.status_line = "updater: staging directory unavailable".into();
            return;
        };
        let tx = self.bg_tx.clone();
        let hwnd = self.msg_hwnd.0 as isize;
        thread::spawn(move || {
            let res = win::updater::download_and_stage_update(&python, &staging_dir, Some(APP_VERSION));
            let _ = tx.send(BgMsg::UpdateStaged(res));
            wake_hwnd(hwnd);
        });
    }
}

fn wake_hwnd(raw: isize) {
    if raw != 0 {
        unsafe {
            let _ = PostMessageW(
                Some(HWND(raw as *mut std::ffi::c_void)),
                WM_APP_BG_WAKE,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }
}

fn open_shell_uri(uri: &str) {
    let Ok(safe) = crate::shell_target::validate_external_shell_uri(uri) else {
        return;
    };
    let wide: Vec<u16> = safe.encode_utf16().chain(Some(0)).collect();
    unsafe {
        let _ = ShellExecuteW(None, w!("open"), PCWSTR(wide.as_ptr()), None, None, SW_SHOWNORMAL);
    }
}

// ============================================================================
// Hidden Tray Owner Window Proc
// ============================================================================

fn create_tray_message_window() -> Result<HWND, String> {
    let hinst = unsafe { GetModuleHandleW(None).unwrap_or_default() };
    let wc = WNDCLASSW {
        lpfnWndProc: Some(tray_wnd_proc),
        hInstance: hinst.into(),
        lpszClassName: TRAY_WND_CLASS,
        ..Default::default()
    };
    unsafe {
        RegisterClassW(&wc);
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            TRAY_WND_CLASS,
            TRAY_WND_TITLE,
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinst.into()),
            None,
        )
        .map_err(|e| format!("CreateWindowExW(tray): {e}"))
    }
}

unsafe extern "system" fn tray_wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let runtime = RUNTIME_PTR.with(|p| p.borrow().clone());
    let Some(rt) = runtime else {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    };
    match msg {
        WM_APP_TRAY => {
            let sub = lparam.0 as u32;
            if sub == WM_LBUTTONUP {
                let mut host = rt.borrow_mut();
                host.opened_from_hotkey = false;
                host.open_command_box(true);
                host.notify_ui();
            } else if sub == WM_RBUTTONUP {
                let action = {
                    let host = rt.borrow();
                    let m = host.model.borrow();
                    let up_title = m.update.menu_title.clone();
                    host.tray.as_ref().and_then(|t| t.show_context_menu(&up_title))
                };
                if let Some(act) = action {
                    let mut host = rt.borrow_mut();
                    match act {
                        TrayAction::OpenCommandBox => {
                            host.opened_from_hotkey = false;
                            host.open_command_box(true);
                        }
                        TrayAction::OpenHistory => host.open_history(),
                        TrayAction::OpenSettings => host.open_settings(None),
                        TrayAction::OpenOnboarding => host.execute_command(UiCommand::RunOnboarding),
                        TrayAction::CheckForUpdates => host.execute_command(UiCommand::CheckForUpdates),
                        TrayAction::Quit => host.execute_command(UiCommand::QuitApp),
                    }
                    host.notify_ui();
                }
            }
            LRESULT(0)
        }
        WM_APP_BG_WAKE => {
            let mut host = rt.borrow_mut();
            host.process_bg_messages();
            host.process_pending_ui_commands();
            host.drain_overlay_events();
            LRESULT(0)
        }
        WM_APP_ACTIVATE_EXISTING => {
            let mut host = rt.borrow_mut();
            host.opened_from_hotkey = false;
            host.open_command_box(true);
            host.notify_ui();
            LRESULT(0)
        }
        super::overlay::WM_APP_OVERLAY_WAKE => {
            let mut host = rt.borrow_mut();
            host.drain_overlay_events();
            LRESULT(0)
        }
        windows::Win32::UI::WindowsAndMessaging::WM_TIMER => {
            if wparam.0 == RUNTIME_TIMER_ID {
                let mut host = rt.borrow_mut();
                host.process_bg_messages();
                host.process_pending_ui_commands();
                host.drain_overlay_events();
                let voice_dirty = host.tick_voice_live_loop();

                // Advance onboarding animated practice guide cleanly
                let prev_guide_tick = host.last_guide_tick;
                let mut touched_guide = false;
                let step_guide = {
                    let mut m = host.model.borrow_mut();
                    let prev_now = m.now_ms;
                    m.now_ms = now_epoch_ms();
                    if let GuidePhase::Running {
                        step: prev_step,
                        elapsed_ms,
                    } = m.guide
                    {
                        let delta = prev_guide_tick
                            .map(|t| t.elapsed().as_millis() as u64)
                            .unwrap_or(50)
                            .clamp(1, 500);
                        touched_guide = true;
                        let next_ms = elapsed_ms + delta;
                        if next_ms >= 3600 {
                            m.guide = GuidePhase::Done;
                            true
                        } else {
                            let next_step = (next_ms / 900) as usize;
                            m.guide = GuidePhase::Running {
                                step: next_step,
                                elapsed_ms: next_ms,
                            };
                            next_step != prev_step
                        }
                    } else {
                        m.current.is_some() && (m.now_ms / 250 != prev_now / 250)
                    }
                };
                if touched_guide {
                    host.last_guide_tick = Some(Instant::now());
                }
                if step_guide || voice_dirty {
                    host.notify_ui();
                }
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

// ============================================================================
// Dedicated Background Session & Monitor Worker Thread
// ============================================================================

fn capture_external_foreground_hwnd() -> Option<isize> {
    let fg = unsafe { GetForegroundWindow() };
    if fg.0.is_null() {
        return None;
    }
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(fg, Some(&mut pid));
    }
    if pid == std::process::id() {
        return None;
    }
    Some(fg.0 as isize)
}

fn is_self_foreground() -> bool {
    let fg = unsafe { GetForegroundWindow() };
    if fg.0.is_null() {
        return false;
    }
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(fg, Some(&mut pid));
    }
    pid == std::process::id()
}

fn wait_until_not_self_foreground(max_wait: Duration) {
    let deadline = Instant::now() + max_wait;
    while is_self_foreground() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(5));
    }
}

fn restore_external_foreground_hwnd(target: Option<isize>) {
    let Some(raw) = target.filter(|&v| v != 0) else {
        wait_until_not_self_foreground(Duration::from_millis(30));
        return;
    };
    let hwnd = HWND(raw as *mut std::ffi::c_void);
    if !unsafe { IsWindow(Some(hwnd)) }.as_bool() {
        wait_until_not_self_foreground(Duration::from_millis(30));
        return;
    }
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        let _ = SetForegroundWindow(hwnd);
    }
    let deadline = Instant::now() + Duration::from_millis(60);
    while Instant::now() < deadline {
        let fg = unsafe { GetForegroundWindow() };
        if fg == hwnd && !is_self_foreground() {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
}

fn run_session_worker(
    rx: mpsc::Receiver<SessionReq>,
    overlay_shared: Arc<Mutex<OverlayShared>>,
    bg_tx: mpsc::Sender<BgMsg>,
    ui_hwnd: isize,
    initial_hotkeys: HotkeyBindings,
    speech_pipeline: win::audio::SharedAudioPipeline,
) {
    let _ = win::init();

    let (monitor, mut hotkey_rx) = match win::monitor::Monitor::start_with_hotkeys(initial_hotkeys) {
        Ok((mon, hrx)) => (Some(Rc::new(mon)), Some(hrx)),
        Err(e) => {
            let _ = bg_tx.send(BgMsg::BrainLog(format!("monitor skipped: {e}")));
            (None, None)
        }
    };

    let mut owned_brain: Option<OwnedBrain> = None;
    let mut client: Option<Client<WsTransport>> = None;
    let mut active_task = false;
    let mut active_live = false;
    let mut active_talk = false;
    let mut prev_log_len = 0usize;
    let mut last_brain_token = String::new();
    let mut last_capture = Instant::now() - Duration::from_secs(5);
    let mut last_state = Instant::now() - Duration::from_secs(5);
    let mut prev_results_total = 0u64;
    let mut last_sent_yield_seq: Option<u64> = None;
    let mut auto_cursor_display = true;

    loop {
        let mut force_capture = false;
        while let Ok(req) = rx.try_recv() {
            match req {
                SessionReq::Shutdown => {
                    drop(client.take());
                    drop(owned_brain.take());
                    return;
                }
                SessionReq::UpdateHotkeys(bindings) => {
                    if let Some(mon) = &monitor {
                        let _ = mon.set_hotkey_bindings(bindings);
                    }
                }
                SessionReq::SetDrawingsVisible(vis) => {
                    if let Some(mon) = &monitor {
                        mon.set_drawings_visible(vis);
                    }
                }
                SessionReq::UpdateMemory(txt) => {
                    if let Some(c) = &mut client {
                        let _ = c.set_memory(&txt);
                    }
                }
                SessionReq::Ask {
                    text,
                    replay,
                    spoken,
                    routine_only,
                } => {
                    if let Some(c) = &mut client {
                        if auto_cursor_display && !active_task && !active_live && !active_talk {
                            let cur = super::overlay::cursor_pos_px();
                            c.sync_fullscreen_cursor_display(cur.x, cur.y);
                        }
                        match c.send_text_options(&text, replay, routine_only, spoken) {
                            Ok(()) => {
                                active_task = true;
                                force_capture = true;
                            }
                            Err(e) => {
                                let _ =
                                    bg_tx.send(BgMsg::StatusChanged(ConnectionStatus::Unreachable(e.clone()), Some(e)));
                                wake_hwnd(ui_hwnd);
                            }
                        }
                    }
                }
                SessionReq::BeginTalk => {
                    if let Some(c) = &mut client {
                        if auto_cursor_display && !active_task && !active_live && !active_talk {
                            let cur = super::overlay::cursor_pos_px();
                            c.sync_fullscreen_cursor_display(cur.x, cur.y);
                        }
                        if c.begin_talk().is_ok() {
                            active_talk = true;
                            force_capture = true;
                            let _ = bg_tx.send(BgMsg::Listening(true));
                            wake_hwnd(ui_hwnd);
                        }
                    }
                }
                SessionReq::EndTalk => {
                    active_talk = false;
                    force_capture = true;
                    if let Some(c) = &mut client {
                        let _ = c.end_audio();
                    }
                    let _ = bg_tx.send(BgMsg::Listening(false));
                    wake_hwnd(ui_hwnd);
                }
                SessionReq::SetLive { on, provider, speak } => {
                    if let Some(c) = &mut client {
                        if on && auto_cursor_display && !active_task && !active_live && !active_talk {
                            let cur = super::overlay::cursor_pos_px();
                            c.sync_fullscreen_cursor_display(cur.x, cur.y);
                        }
                        let res = if on {
                            c.start_live(Some(&provider), speak)
                        } else {
                            c.stop_live()
                        };
                        match res {
                            Ok(()) => {
                                active_live = on;
                                if active_live {
                                    force_capture = true;
                                }
                            }
                            Err(e) => {
                                active_live = false;
                                let _ = bg_tx.send(BgMsg::BrainLog(format!("live mode failed: {e}")));
                                if on {
                                    let _ = bg_tx.send(BgMsg::LiveError(e));
                                }
                                wake_hwnd(ui_hwnd);
                            }
                        }
                    } else if on {
                        active_live = false;
                        let _ = bg_tx.send(BgMsg::LiveError("Brain is not connected yet.".into()));
                        wake_hwnd(ui_hwnd);
                    }
                }
                SessionReq::StopTask => {
                    active_task = false;
                    active_live = false;
                    active_talk = false;
                    if let Some(c) = &mut client {
                        let _ = c.stop_task();
                        force_capture = true;
                    }
                }
                SessionReq::InsertAnswer(txt) => {
                    if let Some(c) = &mut client {
                        let _ = c.insert_answer(&txt);
                        force_capture = true;
                    }
                }
                SessionReq::YieldAck { seq } => {
                    if let Some(c) = &mut client {
                        let _ = c.acknowledge_yield(seq);
                        let new_total = c.total_results();
                        if new_total > prev_results_total {
                            prev_results_total = new_total;
                            force_capture = true;
                        }
                    }
                }
                SessionReq::StartOrReconnect(params) => {
                    drop(client.take());
                    last_sent_yield_seq = None;
                    auto_cursor_display = params.capture_display.is_none();
                    let _ = bg_tx.send(BgMsg::StatusChanged(
                        ConnectionStatus::Connecting,
                        Some("Starting brain...".into()),
                    ));
                    wake_hwnd(ui_hwnd);

                    let connect_res =
                        connect_session(&params, &mut owned_brain, &overlay_shared, &monitor, &speech_pipeline);
                    let cur_token = owned_brain.as_ref().map(|b| b.token.as_str()).unwrap_or("");
                    if cur_token != last_brain_token {
                        last_brain_token = cur_token.to_string();
                        prev_log_len = 0;
                    }
                    match connect_res {
                        Ok(c) => {
                            prev_results_total = c.total_results();
                            client = Some(c);
                            let _ = bg_tx.send(BgMsg::StatusChanged(ConnectionStatus::Connected, None));
                        }
                        Err(err) => {
                            prev_results_total = 0;
                            let _ = bg_tx.send(BgMsg::StatusChanged(
                                ConnectionStatus::Unreachable(err.clone()),
                                Some(err),
                            ));
                        }
                    }
                    wake_hwnd(ui_hwnd);
                }
            }
        }

        if let Some(hrx) = &mut hotkey_rx {
            while let Ok(hev) = hrx.try_recv() {
                let act = match hev {
                    HotkeyEvent::Pressed(a) => a,
                    HotkeyEvent::Released(HotkeyAction::Talk) => {
                        let _ = bg_tx.send(BgMsg::HotkeyTriggered(HotkeyAction::Talk));
                        wake_hwnd(ui_hwnd);
                        continue;
                    }
                    HotkeyEvent::Released(_) => continue,
                };
                let _ = bg_tx.send(BgMsg::HotkeyTriggered(act));
                wake_hwnd(ui_hwnd);
            }
        }

        if let Some(c) = &mut client {
            let _ = c.poll_user();
            let _ = c.poll_overlay();
            if active_live || active_talk {
                let _ = c.poll_audio();
            }

            let now = Instant::now();
            let need_capture = force_capture
                || (active_live && now.duration_since(last_capture) >= Duration::from_millis(250))
                || (active_task && now.duration_since(last_capture) >= Duration::from_millis(250));
            if need_capture {
                match c.capture_once() {
                    Ok(true) => {
                        force_capture = false;
                    }
                    Ok(false) => {
                        force_capture = false;
                    }
                    Err(e) => {
                        c.set_frames_held(Some(e));
                        force_capture = false;
                    }
                }
                last_capture = now;
            }

            if force_capture || now.duration_since(last_state) >= Duration::from_millis(80) {
                let cur_pt = super::overlay::cursor_pos_px();
                if c.publish_state(
                    Point {
                        x: cur_pt.x,
                        y: cur_pt.y,
                    },
                    force_capture,
                )
                .unwrap_or(false)
                    && (active_live || active_task)
                    && !need_capture
                {
                    if let Err(e) = c.capture_once() {
                        c.set_frames_held(Some(e));
                    }
                    last_capture = now;
                }
                last_state = now;
            }

            // Drain both queued binary VoiceOut audio chunks and JSON brain events
            // together so audio bursts never stall subsequent control events.
            let mut pending: Vec<BrainEvent> = Vec::new();
            let mut pump_err: Option<String> = None;
            match c.pump_next(Duration::from_millis(12)) {
                Ok(PumpOutcome::Idle) => {}
                Ok(first) => {
                    if let PumpOutcome::Event(ev) = first {
                        pending.push(ev);
                    }
                    for _ in 0..64 {
                        match c.pump_next(Duration::ZERO) {
                            Ok(PumpOutcome::Event(ev)) => pending.push(ev),
                            Ok(PumpOutcome::Media) => continue,
                            Ok(PumpOutcome::Idle) => break,
                            Err(e) => {
                                pump_err = Some(e);
                                break;
                            }
                        }
                    }
                }
                Err(e) => pump_err = Some(e),
            }
            if let Some(err) = pump_err {
                client = None;
                active_task = false;
                active_live = false;
                active_talk = false;
                prev_results_total = 0;
                let _ = bg_tx.send(BgMsg::StatusChanged(
                    ConnectionStatus::Unreachable(err.clone()),
                    Some(err),
                ));
                wake_hwnd(ui_hwnd);
            } else {
                if !pending.is_empty() {
                    let mut batch_has_open = false;
                    for ev in pending {
                        if let BrainEvent::TaskUpdated(ref tu) = ev {
                            active_task = tu.state == "active";
                        }
                        if let BrainEvent::LiveState(ref ls) = ev {
                            active_live = ls.on;
                        }
                        if let BrainEvent::Commands(ref cmds) = ev
                            && cmds.cmds.iter().any(|cmd| command_is_open(&cmd.line))
                        {
                            batch_has_open = true;
                        }
                        let _ = bg_tx.send(BgMsg::BrainEvent(ev));
                    }
                    if let Some(seq) = c.pending_yield_seq()
                        && last_sent_yield_seq != Some(seq)
                    {
                        last_sent_yield_seq = Some(seq);
                        let _ = bg_tx.send(BgMsg::YieldForCommands {
                            seq,
                            has_open: batch_has_open,
                        });
                    }
                    wake_hwnd(ui_hwnd);
                }
                let new_total = c.total_results();
                if new_total > prev_results_total {
                    prev_results_total = new_total;
                    if let Err(e) = c.capture_once() {
                        c.set_frames_held(Some(e));
                    }
                    let cur_pt = super::overlay::cursor_pos_px();
                    let _ = c.publish_state(
                        Point {
                            x: cur_pt.x,
                            y: cur_pt.y,
                        },
                        true,
                    );
                    last_capture = Instant::now();
                    last_state = last_capture;
                }
            }
            if let Some(c) = &mut client {
                for line in c.drain_consumed_events() {
                    let _ = bg_tx.send(BgMsg::ClientLog(line));
                }
            }
        } else {
            thread::sleep(Duration::from_millis(30));
        }

        if let Some(ob) = &mut owned_brain {
            if let Some(why) = ob.started.exited() {
                let tail = ob.started.all_output();
                if tail.len() > prev_log_len {
                    for line in &tail[prev_log_len..] {
                        let _ = bg_tx.send(BgMsg::BrainLog(line.clone()));
                    }
                }
                client = None;
                owned_brain = None;
                prev_log_len = 0;
                last_brain_token.clear();
                let _ = bg_tx.send(BgMsg::StatusChanged(
                    ConnectionStatus::Unreachable(why.clone()),
                    Some(why),
                ));
                wake_hwnd(ui_hwnd);
            } else {
                let lines = ob.started.all_output();
                if lines.len() < prev_log_len {
                    prev_log_len = 0;
                }
                if lines.len() > prev_log_len {
                    for line in &lines[prev_log_len..] {
                        let _ = bg_tx.send(BgMsg::BrainLog(line.clone()));
                    }
                    prev_log_len = lines.len();
                    wake_hwnd(ui_hwnd);
                }
            }
        }
    }
}

fn find_free_brain_addr(preferred: SocketAddr) -> Result<SocketAddr, String> {
    if matches!(
        owner::listener(preferred, Duration::from_millis(200)),
        owner::Listener::Nothing
    ) {
        return Ok(preferred);
    }
    let ip = preferred.ip();
    let base_port = preferred.port();
    for offset in 1..=20u16 {
        if let Some(port) = base_port.checked_add(offset) {
            let cand = SocketAddr::new(ip, port);
            if matches!(
                owner::listener(cand, Duration::from_millis(80)),
                owner::Listener::Nothing
            ) {
                return Ok(cand);
            }
        }
    }
    Err(format!(
        "No free local port found near {} ({}..={}). Close any extra Voxis brain windows and retry.",
        preferred,
        base_port,
        base_port.saturating_add(20)
    ))
}

fn connect_session(
    params: &SessionParams,
    owned_brain: &mut Option<OwnedBrain>,
    overlay_shared: &Arc<Mutex<OverlayShared>>,
    monitor: &Option<Rc<win::monitor::Monitor>>,
    speech_pipeline: &win::audio::SharedAudioPipeline,
) -> Result<Client<WsTransport>, String> {
    let mut target_url = params.brain_url.clone();
    let mut owner_token = None;

    if params.auto_start_brain {
        let preferred_addr = loopback_addr(&params.brain_url)?;
        let spec = super::store::provider_spec(&params.provider, &params.model);
        let stt = super::store::resolve_stt_spec(&params.settings, &params.keys);

        let reusable = if let Some(ob) = owned_brain.as_mut() {
            ob.provider_spec == spec
                && ob.stt == stt
                && ob.grounder == params.grounder
                && ob.keys == params.keys
                && ob.started.exited().is_none()
                && brain::listening(ob.addr)
        } else {
            false
        };

        if reusable {
            if let Some(ob) = owned_brain.as_ref() {
                target_url = owner::url(ob.addr);
                owner_token = Some(ob.token.clone());
            }
        } else {
            if owned_brain.take().is_some() {
                // Allow the previous local brain socket to close cleanly before binding.
                let deadline = Instant::now() + Duration::from_millis(600);
                while Instant::now() < deadline && brain::listening(preferred_addr) {
                    thread::sleep(Duration::from_millis(30));
                }
            }
            let addr = find_free_brain_addr(preferred_addr)?;
            let python = find_python_exe().ok_or_else(|| brain::START_HINT.to_string())?;
            let tok = owner::random_hex()?;
            let cmd = build_brain_command_with_grounder(
                &python,
                addr,
                &tok,
                &spec,
                stt.as_deref(),
                params.grounder.as_deref(),
                &params.keys,
            );
            let started = StartedBrain::start(cmd, addr, brain::START_WAIT)?;
            *owned_brain = Some(OwnedBrain {
                started,
                addr,
                token: tok.clone(),
                provider_spec: spec,
                stt,
                grounder: params.grounder.clone(),
                keys: params.keys.clone(),
            });
            target_url = owner::url(addr);
            owner_token = Some(tok);
        }
    }

    let is_bg = matches!(params.mode, Mode::Background | Mode::Drive);
    let target = if params.capture_mode == CaptureMode::App && !params.private_app.trim().is_empty() {
        Some(win::find_target(&params.private_app)?)
    } else {
        None
    };
    let mut b: Backends = win::backends_with_audio(
        target,
        is_bg,
        win::capture::CaptureOptions::default(),
        Box::new(speech_pipeline.make_backend()),
    )?;
    b.overlay = Box::new(WinOverlayBackend::new(overlay_shared.clone()));

    let mut cfg = ClientConfig::new(crate::CLIENT_NAME);
    cfg.mode = params.mode;
    cfg.drive_consent = params.drive_consent;
    cfg.confirm = if params.confirm_risky {
        ConfirmPolicy::Prompt
    } else {
        ConfirmPolicy::Approve
    };
    cfg.confirmations = Some(params.confirm_risky);
    cfg.owner_token = owner_token;
    cfg.draw_enabled = params.draw_enabled;
    cfg.draw_visible = params.draw_visible;
    cfg.voice_out = params.voice_out;
    let displays = b.capture.displays();
    let windows = b.capture.windows();
    let cur_pt = super::overlay::cursor_pos_px();
    let selected_display = voxis_client_core::privacy::resolve_display(
        params.capture_display,
        target,
        Some((cur_pt.x, cur_pt.y)),
        &displays,
        &windows,
    );
    cfg.scope = if let Some(t) = target {
        CaptureScope::Private {
            display: selected_display,
            binding: t,
            name: params.private_app.clone(),
        }
    } else {
        CaptureScope::FullScreen {
            display: selected_display,
        }
    };

    let transport = WsTransport::connect(&target_url, Duration::from_secs(5))?;
    let mut client = Client::new(cfg, transport, b);
    client.set_yield_gate(true);
    if let Some(mon) = monitor {
        let m = mon.clone();
        client.set_user_monitor(Box::new(move || m.drain()));
    }
    let _created = client.start(Duration::from_secs(10))?;
    if !params.memory_context.is_empty() {
        let _ = client.set_memory(&params.memory_context);
    }
    Ok(client)
}
