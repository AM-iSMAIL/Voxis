//! Shared pure-Rust UI state model and user-intent commands for the native
//! Windows desktop views (`CommandBox`, `Onboarding`, `Settings`, `History`, `Disclosure`).

use std::collections::{BTreeMap, BTreeSet};

use voxis_client_core::protocol::Mode;

use super::render::TextFieldState;
use super::store::{
    AgentAccount, AgentCli, AppSettings, CaptureMode, Consent, DiagnosticReport, Disclosure, HistoryStore, KeyVerdict,
    MemoryStore, ModelChoice, ModelChoiceOffer, OnboardingFlow, SpeechInstall, StepRecord, StepStatus, TaskRecord,
    VoiceEngine, now_epoch_ms, provider_by_name, provider_spec, selected_stt_and_account,
};
use super::theme::BuddyState;
use crate::readiness_core::ReadinessStatus;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectionStatus {
    Off,
    Connecting,
    Connected,
    Unreachable(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsTab {
    General,
    Voice,
    Models,
    Safety,
    Shortcuts,
    Privacy,
    About,
}

impl SettingsTab {
    pub const ALL: [Self; 7] = [
        Self::General,
        Self::Voice,
        Self::Models,
        Self::Safety,
        Self::Shortcuts,
        Self::Privacy,
        Self::About,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::Voice => "Voice",
            Self::Models => "Models",
            Self::Safety => "Safety",
            Self::Shortcuts => "Shortcuts",
            Self::Privacy => "Privacy",
            Self::About => "About",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyCheckPhase {
    Idle,
    Checking,
    Done(KeyVerdict),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuidePhase {
    Idle,
    Running { step: usize, elapsed_ms: u64 },
    Done,
}

impl GuidePhase {
    pub fn running(self) -> bool {
        matches!(self, Self::Running { .. })
    }

    pub fn caption(self) -> &'static str {
        match self {
            Self::Idle => "See a practice run inside that window. Nothing on your PC moves.",
            Self::Running { step: 0, .. } => "Thinking: planning steps in the practice window...",
            Self::Running { step: 1, .. } => "Aiming: pointing to the Search field...",
            Self::Running { step: 2, .. } => "Clicking: typing a sample search...",
            Self::Running { .. } => "Reading results...",
            Self::Done => "Done: Voxis planned, pointed, and verified the practice search.",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FirstLookPhase {
    Idle,
    Running,
    Done { ms: Option<u64> },
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DemoPhase {
    Idle,
    Running,
    Done { planned: usize, said: Option<String> },
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateUiState {
    pub checking: bool,
    pub menu_title: String,
    pub banner_note: Option<String>,
    pub notes_url: Option<String>,
    pub latest_version: Option<String>,
    pub staged_path: Option<std::path::PathBuf>,
    pub status_line: String,
}

impl Default for UpdateUiState {
    fn default() -> Self {
        Self {
            checking: false,
            menu_title: "Check for Updates...".into(),
            banner_note: None,
            notes_url: None,
            latest_version: None,
            staged_path: None,
            status_line: "Up to date".into(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ActiveField {
    None,
    CommandAsk,
    SettingsBrainUrl,
    SettingsModel,
    SettingsApiKey,
    SettingsAppNotesApp,
    SettingsAppNotesText,
    SettingsShortcutEdit,
    HistorySearch,
    OnboardingApiKey,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiCommand {
    ConnectBrain,
    RetryConnect,
    Ask {
        text: String,
        replay: bool,
    },
    StopTask,
    ToggleListening,
    SetLive(bool),
    SetMode(Mode),
    EnableDrive,
    DismissDrivePrompt,
    AcceptModelOffer,
    CopyAnswer,
    InsertAnswer,
    CopyDiagnosticReport,
    DismissAnswer,
    SaveSettings,
    SetLaunchAtLogin(bool),
    RunOnboarding,
    OpenSettings(Option<SettingsTab>),
    OpenHistory,
    OpenDisclosure,
    OpenCommandBox,
    ToggleMaximize,
    SpeakAnswer,
    AcceptDisclosure,
    DismissDisclosure,
    SetCaptureMode(CaptureMode),
    SetCaptureDisplay(Option<u32>),
    SetPrivateApp(String),
    ChooseProvider(String),
    AcceptFirstLook,
    RunDemo,
    RunInstantDemo,
    StartPracticeGuide,
    BeginAgentSignIn(AgentCli),
    ProbeAgents,
    CheckAndSaveKey {
        account: String,
        provider: String,
        value: String,
    },
    DeleteKey(String),
    RefreshReadiness,
    OpenWindowsSettings(&'static str),
    RefreshSpeechModels,
    InstallSpeechModel(String),
    RemoveSpeechModel(String),
    CancelSpeechInstall,
    SelectSpeechModel(String),
    PlayTestReply,
    RefreshAudioAndVoices,
    AddAppNote {
        app: String,
        note: String,
    },
    RemoveAppNotes {
        app: String,
    },
    ClearMemory,
    ClearHistory,
    StartRecordingShortcut(usize), // 0 = talk, 1 = open, 2 = stop
    ResetShortcuts,
    ApplyHotkeyBindings,
    SetDrawingsVisible(bool),
    ReplayHistoryTask(String),
    CopyHistoryTsv(String),
    CheckForUpdates,
    DownloadAndStageUpdate,
    OpenExternalUrl(String),
    AutoDetectModels,
    SelectDetectedModel(String),
    QuitApp,
}

pub struct AppModel {
    pub settings: AppSettings,
    pub consent: Consent,
    pub history: HistoryStore,
    pub memory: MemoryStore,
    pub disclosure_shown_recipients: Vec<String>,
    pub status: ConnectionStatus,
    pub buddy_state: BuddyState,
    pub activity_word: Option<String>,
    pub countdown: u32,
    pub live: bool,
    pub live_detail: Option<String>,
    pub listening: bool,
    pub voice_speaking: bool,
    pub mic_level: f64,
    pub mic_history: [f32; 16],
    pub brain_note: Option<String>,
    pub talk_moved_note: Option<String>,
    pub shortcut_note: Option<String>,
    pub update: UpdateUiState,

    // Command Box fields & response
    pub draft: TextFieldState,
    pub answer: Option<String>,
    pub answer_is_problem: bool,
    pub answer_note: Option<String>,
    pub current: Option<TaskRecord>,
    pub now_ms: i64,

    // Onboarding
    pub onboarding: OnboardingFlow,
    pub onboarding_open: bool,
    pub settings_open: bool,
    pub history_open: bool,
    pub command_box_open: bool,
    pub main_maximized: bool,
    pub disclosure_open: bool,
    pub pending_disclosure_live: bool,
    pub drive_consent_prompt: bool,
    pub first_look: FirstLookPhase,
    pub first_look_available: bool,
    pub demo: DemoPhase,
    pub guide: GuidePhase,
    pub manual_open: Option<bool>,
    pub onboarding_key_draft: TextFieldState,
    pub onboarding_key_check: KeyCheckPhase,
    pub launch_at_login: bool,
    pub launch_note: Option<String>,

    // Agent / CredMan / Readiness / Voice / Notes
    pub agent_accounts: BTreeMap<AgentCli, AgentAccount>,
    pub saved_keys: BTreeSet<String>,
    pub readiness: Option<ReadinessStatus>,
    pub audio_devices: Vec<String>,
    pub voices: Vec<String>,
    pub app_choices: Vec<String>,
    pub speech_install: SpeechInstall,

    // Settings UI transient state
    pub settings_tab: SettingsTab,
    pub settings_brain_field: TextFieldState,
    pub settings_model_field: TextFieldState,
    pub settings_key_field: TextFieldState,
    pub settings_key_replacing: bool,
    pub settings_key_check: KeyCheckPhase,
    pub detected_models: BTreeMap<String, Vec<String>>,
    pub probing_models: bool,
    pub model_probe_note: Option<String>,
    pub recording_shortcut: Option<usize>, // 0 = talk, 1 = open, 2 = stop
    pub shortcut_error: Option<String>,
    pub notes_app_field: TextFieldState,
    pub notes_text_field: TextFieldState,
    pub app_notes: Vec<(String, String)>,
    pub notes_error: Option<String>,
    pub settings_report_note: Option<String>,

    // History UI transient state
    pub history_search: TextFieldState,
    pub history_selection: Option<String>,
    pub history_copied: bool,

    // Focus & popup dropdowns
    pub active_field: ActiveField,
    pub dropdown_open: Option<&'static str>,

    // Brain logs for diagnostics (redacted on export)
    pub brain_log_lines: Vec<String>,
    pub client_log_lines: Vec<String>,
    pub session_count: usize,

    pub commands: Vec<UiCommand>,
}

impl AppModel {
    pub fn new(settings: AppSettings, history: HistoryStore, memory: MemoryStore) -> Self {
        let consent = Consent::from_stored(settings.disclosure_recipients.as_deref());
        let mut settings_brain_field = TextFieldState::default();
        settings_brain_field.set_text(&settings.brain_url);
        let mut settings_model_field = TextFieldState::default();
        settings_model_field.set_text(&settings.model);
        let mut m = Self {
            settings,
            consent,
            history,
            memory,
            disclosure_shown_recipients: Vec::new(),
            status: ConnectionStatus::Off,
            buddy_state: BuddyState::Idle,
            activity_word: None,
            countdown: 3,
            live: false,
            live_detail: None,
            listening: false,
            voice_speaking: false,
            mic_level: 0.0,
            mic_history: [0.0; 16],
            brain_note: None,
            talk_moved_note: None,
            shortcut_note: None,
            update: UpdateUiState::default(),
            draft: TextFieldState::default(),
            answer: None,
            answer_is_problem: false,
            answer_note: None,
            current: None,
            now_ms: now_epoch_ms(),
            onboarding: OnboardingFlow::new(super::store::OnboardingStep::Agent),
            onboarding_open: false,
            settings_open: false,
            history_open: false,
            command_box_open: false,
            main_maximized: false,
            disclosure_open: false,
            pending_disclosure_live: false,
            drive_consent_prompt: false,
            first_look: FirstLookPhase::Idle,
            first_look_available: true,
            demo: DemoPhase::Idle,
            guide: GuidePhase::Idle,
            manual_open: None,
            onboarding_key_draft: TextFieldState {
                password: true,
                ..Default::default()
            },
            onboarding_key_check: KeyCheckPhase::Idle,
            launch_at_login: false,
            launch_note: None,
            agent_accounts: BTreeMap::new(),
            saved_keys: BTreeSet::new(),
            readiness: None,
            audio_devices: Vec::new(),
            voices: Vec::new(),
            app_choices: Vec::new(),
            speech_install: SpeechInstall::new(),
            settings_tab: SettingsTab::General,
            settings_brain_field,
            settings_model_field,
            settings_key_field: TextFieldState {
                password: true,
                ..Default::default()
            },
            settings_key_replacing: false,
            settings_key_check: KeyCheckPhase::Idle,
            detected_models: BTreeMap::new(),
            probing_models: false,
            model_probe_note: None,
            recording_shortcut: None,
            shortcut_error: None,
            notes_app_field: TextFieldState::default(),
            notes_text_field: TextFieldState::default(),
            app_notes: Vec::new(),
            notes_error: None,
            settings_report_note: None,
            history_search: TextFieldState::default(),
            history_selection: None,
            history_copied: false,
            active_field: ActiveField::None,
            dropdown_open: None,
            brain_log_lines: Vec::new(),
            client_log_lines: Vec::new(),
            session_count: 0,
            commands: Vec::new(),
        };
        m.history_selection = m
            .history
            .tasks
            .iter()
            .find(|t| t.state != "active")
            .or_else(|| m.history.tasks.first())
            .map(|t| t.id.clone());
        m
    }

    pub fn push_mic_sample(&mut self, level: f32) {
        self.mic_history.rotate_left(1);
        self.mic_history[15] = level.clamp(0.0, 1.0);
    }

    pub fn short_model_label(&self) -> String {
        let model = self.settings.model.trim();
        let compact = model
            .strip_prefix("gemini-")
            .or_else(|| model.strip_prefix("claude-"))
            .unwrap_or(model);
        if compact.is_empty() {
            self.settings.provider.clone()
        } else {
            format!("{} · {compact}", self.settings.provider)
        }
    }

    pub fn push_cmd(&mut self, cmd: UiCommand) {
        self.commands.push(cmd);
    }

    pub fn key_is_saved(&self, account: &str) -> bool {
        self.saved_keys.contains(account)
    }

    pub fn voice_stays_local(&self) -> bool {
        if !self.settings.voice_local {
            return false;
        }
        // Enabling Live with no installed local speech model turns voice_local off.
        !((self.live || self.pending_disclosure_live) && self.settings.speech_model.trim().is_empty())
    }

    pub fn live_provider_active(&self) -> Option<&str> {
        if (self.live || self.pending_disclosure_live) && !self.voice_stays_local() {
            Some(self.settings.live_provider.as_str())
        } else {
            None
        }
    }

    pub fn active_cloud_grounder(&self) -> Option<&'static str> {
        let live = self.live_provider_active()?;
        let planner_vendor = provider_by_name(&self.settings.provider).vendor;
        if matches!(planner_vendor, "ollama" | "fake") {
            return None;
        }
        let live_vendor = live.split(':').next().unwrap_or("").trim();
        if Disclosure::company(live_vendor) == Some("Google") || Disclosure::company(planner_vendor) == Some("Google") {
            Some("gemini:gemini-3.1-flash-lite")
        } else {
            None
        }
    }

    pub fn active_cloud_stt(&self) -> Option<String> {
        if self.voice_stays_local() {
            return None;
        }
        let (stt, _) = selected_stt_and_account(&self.settings, |acc| self.key_is_saved(acc));
        stt.filter(|s| Disclosure::spec_recipient(s).is_some())
    }

    pub fn openai_tts_active(&self) -> bool {
        self.settings.voice_on
            && self.settings.voice_engine == VoiceEngine::OpenAI
            && self.key_is_saved("OPENAI_API_KEY")
    }

    pub fn effective_mode(&self) -> Mode {
        super::store::effective_mode(self.settings.mode, &self.settings.provider, self.settings.drive_consent)
    }

    pub fn recipients(&self) -> Vec<String> {
        let model = if self.settings.model.trim().is_empty() {
            None
        } else {
            Some(self.settings.model.as_str())
        };
        Disclosure::recipients(
            &self.settings.provider,
            model,
            self.live_provider_active(),
            self.active_cloud_grounder(),
            self.active_cloud_stt().as_deref(),
            self.openai_tts_active(),
            self.voice_stays_local(),
        )
    }

    pub fn disclosure_accepted(&self) -> bool {
        self.consent.covers(&self.recipients())
    }

    pub fn disclosure_text(&self) -> String {
        Disclosure::first_run(
            &self.recipients(),
            self.voice_stays_local(),
            self.settings.companion.memory_enabled,
        )
    }

    pub fn disclosure_new_line(&self) -> Option<String> {
        let unaccepted = self.consent.unaccepted(&self.recipients());
        if unaccepted.is_empty() || self.consent.stored().is_none() {
            None
        } else {
            Some(format!("Now includes {}.", Disclosure::list(&unaccepted)))
        }
    }

    pub fn sending_text(&self) -> String {
        Disclosure::indicator(
            self.settings.capture_mode,
            self.shared_app(),
            &self.recipients(),
            self.voice_stays_local(),
            false,
        )
    }

    pub fn shared_app(&self) -> Option<&str> {
        if self.settings.capture_mode == CaptureMode::App {
            let trimmed = self.settings.private_app.trim();
            if !trimmed.is_empty() {
                return Some(trimmed);
            }
        }
        None
    }

    pub fn tray_tooltip(&self) -> String {
        let talk = super::store::CompanionSettings::display_shortcut(&self.settings.companion.talk);
        if self.status == ConnectionStatus::Connected {
            format!("Voxis — Click to open. Hold {talk} to talk. {}", self.sending_text())
        } else {
            format!("Voxis — Click to open. Hold {talk} to talk.")
        }
    }

    pub fn tray_active(&self) -> bool {
        self.listening || self.live || self.current.is_some()
    }

    pub fn model_offer(&self) -> Option<ModelChoiceOffer> {
        let chatgpt_ready = self.agent_accounts.get(&AgentCli::Codex).is_some_and(|a| a.signed_in());
        ModelChoice::offer(&self.settings.provider, chatgpt_ready, &|acc| self.key_is_saved(acc))
    }

    pub fn has_provider_key(&self) -> bool {
        let info = super::store::provider_by_name(&self.settings.provider);
        info.key_account.is_none_or(|acc| self.key_is_saved(acc))
    }

    pub fn onboarding_facts(&self) -> super::store::OnboardingFacts {
        let (cap_ok, mic_ok) = match &self.readiness {
            Some(r) => (
                r.capture_available,
                matches!(
                    r.microphone,
                    crate::readiness_core::MicConsent::Allowed | crate::readiness_core::MicConsent::NotAsked
                ) && !r.mic_devices.is_empty(),
            ),
            None => (true, true),
        };
        super::store::OnboardingFacts {
            consent_covered: self.disclosure_accepted(),
            permissions_granted: cap_ok && mic_ok,
        }
    }

    pub fn recent_tasks(&self) -> Vec<&TaskRecord> {
        let active_id = self.current.as_ref().map(|c| c.id.as_str());
        self.history
            .tasks
            .iter()
            .filter(|t| Some(t.id.as_str()) != active_id && t.state != "active")
            .take(3)
            .collect()
    }

    pub fn provider_spec(&self) -> String {
        provider_spec(&self.settings.provider, &self.settings.model)
    }

    pub fn diagnostic_report(&self) -> String {
        let secrets: Vec<String> = self
            .saved_keys
            .iter()
            .filter_map(|k| crate::win::creds::get(k).ok().flatten())
            .collect();
        let last_task = self.current.as_ref().or_else(|| self.history.tasks.first());
        let last_problem = if self.answer_is_problem {
            self.answer.as_deref()
        } else {
            self.brain_note.as_deref()
        };
        let brain_log = self.brain_log_lines.join("\n");
        let client_log = self.client_log_lines.join("\n");
        let logs = [("brain.log", brain_log.as_str()), ("client.log", client_log.as_str())];
        DiagnosticReport::build(
            &self.settings,
            self.readiness.as_ref(),
            last_task,
            last_problem,
            &logs,
            &secrets,
            dirs_home().as_deref(),
        )
    }

    pub fn status_badge(&self) -> (&'static str, BuddyState) {
        match &self.status {
            ConnectionStatus::Off => ("Not connected", BuddyState::Idle),
            ConnectionStatus::Connecting => ("Connecting", BuddyState::Listening),
            ConnectionStatus::Unreachable(_) => ("Not reachable", BuddyState::Error),
            ConnectionStatus::Connected => {
                if self.listening {
                    ("Listening", BuddyState::Listening)
                } else if self.current.is_some() {
                    match self.buddy_state {
                        BuddyState::Waiting => ("Waiting", BuddyState::Waiting),
                        BuddyState::Working => ("Acting", BuddyState::Working),
                        _ => ("Working", BuddyState::Thinking),
                    }
                } else {
                    ("Ready", BuddyState::Idle)
                }
            }
        }
    }

    pub fn active_field_mut(&mut self) -> Option<&mut TextFieldState> {
        match self.active_field {
            ActiveField::CommandAsk => Some(&mut self.draft),
            ActiveField::SettingsBrainUrl => Some(&mut self.settings_brain_field),
            ActiveField::SettingsModel => Some(&mut self.settings_model_field),
            ActiveField::SettingsApiKey => Some(&mut self.settings_key_field),
            ActiveField::SettingsAppNotesApp => Some(&mut self.notes_app_field),
            ActiveField::SettingsAppNotesText => Some(&mut self.notes_text_field),
            ActiveField::HistorySearch => Some(&mut self.history_search),
            ActiveField::OnboardingApiKey => Some(&mut self.onboarding_key_draft),
            ActiveField::None | ActiveField::SettingsShortcutEdit => None,
        }
    }
}

fn dirs_home() -> Option<String> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(|s| s.to_string_lossy().into_owned())
}

pub fn format_elapsed(secs: f64) -> String {
    let total = secs.max(0.0).floor() as u64;
    format!("{}:{:02}", total / 60, total % 60)
}

pub fn format_ago(started_ms: i64, now_ms: i64) -> String {
    let diff_s = ((now_ms - started_ms).max(0) / 1000) as u64;
    if diff_s < 3600 {
        format!("{}m", (diff_s / 60).max(1))
    } else if diff_s < 86_400 {
        format!("{}h", diff_s / 3600)
    } else {
        format!("{}d", diff_s / 86_400)
    }
}

pub fn format_clock_time(epoch_ms: i64) -> String {
    let secs = (epoch_ms.max(0) / 1000) % 86_400;
    let h = (secs / 3600) % 24;
    let m = (secs % 3600) / 60;
    format!("{h:02}:{m:02}")
}

/// Sample UI state shaped like `Shots.swift` so `--shot` renders rich previews
/// without touching real CredMan, microphone, or user settings.
pub fn sample_model(now_ms: i64) -> AppModel {
    let settings = AppSettings {
        mode: Mode::Background,
        provider: "Anthropic".into(),
        model: "claude-sonnet-4-6".into(),
        drive_consent: true,
        onboarded: true,
        disclosure_recipients: Some(vec!["Anthropic".into(), "OpenAI".into()]),
        ..Default::default()
    };

    let mut history = HistoryStore::new(std::path::PathBuf::from("voxis-shot-history.json"));

    let step = |id: &str, line: &str, text: &str, st: StepStatus, c: [f64; 6], waited: Option<f64>| {
        let mut s = StepRecord::new(id, line, text, st);
        s.see_ms = Some(c[0]);
        s.send_ms = Some(c[1]);
        s.think_ms = Some(c[2]);
        s.act_ms = Some(c[3]);
        s.app_ms = Some(c[4]);
        s.check_ms = Some(c[5]);
        s.waited_ms = waited;
        s
    };

    let mut current = TaskRecord {
        id: "9".into(),
        run: Some("run-9".into()),
        title: "Search for Jev".into(),
        state: "active".into(),
        started_ms: now_ms - 6_000,
        ended_ms: None,
        mode: "background".into(),
        notes: Vec::new(),
        steps: vec![
            step(
                "c1",
                "say \"search for Jev\"",
                "Heard \"search for Jev\"",
                StepStatus::Done,
                [120.0, 60.0, 520.0, 40.0, 80.0, 80.0],
                None,
            ),
            step(
                "c2",
                "click 712 116",
                "Clicked the search field",
                StepStatus::Done,
                [90.0, 40.0, 610.0, 60.0, 210.0, 130.0],
                None,
            ),
            step(
                "c3",
                "type \"Jev\"",
                "Typed \"Jev\"",
                StepStatus::Done,
                [80.0, 40.0, 430.0, 90.0, 120.0, 80.0],
                None,
            ),
            step(
                "c4",
                "click 852 116",
                "Press Search",
                StepStatus::Waiting,
                [0.0; 6],
                None,
            ),
            step(
                "c5",
                "done \"Check the results\"",
                "Check the results",
                StepStatus::Todo,
                [0.0; 6],
                None,
            ),
        ],
    };
    current.steps[3].see_ms = None;
    current.steps[3].send_ms = None;
    current.steps[3].think_ms = None;
    current.steps[3].act_ms = None;
    current.steps[3].app_ms = None;
    current.steps[3].check_ms = None;
    current.steps[4].see_ms = None;
    current.steps[4].send_ms = None;
    current.steps[4].think_ms = None;
    current.steps[4].act_ms = None;
    current.steps[4].app_ms = None;
    current.steps[4].check_ms = None;

    let t1 = TaskRecord {
        id: "1".into(),
        run: None,
        title: "Open Outlook and archive today's newsletters".into(),
        state: "done".into(),
        started_ms: now_ms - 1_200_000,
        ended_ms: Some(now_ms - 1_194_400),
        mode: "drive".into(),
        notes: vec!["Archived 4 newsletter threads into Archive.".into()],
        steps: vec![
            step(
                "1a",
                "click 220 84",
                "Focused Inbox list",
                StepStatus::Done,
                [110.0, 55.0, 640.0, 45.0, 140.0, 120.0],
                None,
            ),
            step(
                "1b",
                "key ctrl+shift+e",
                "Archived newsletters (asked first)",
                StepStatus::Done,
                [90.0, 40.0, 480.0, 2900.0, 220.0, 150.0],
                Some(2650.0),
            ),
            step(
                "1c",
                "done \"Archived 4 threads\"",
                "Verified Archive folder updated",
                StepStatus::Done,
                [85.0, 40.0, 390.0, 20.0, 90.0, 110.0],
                None,
            ),
        ],
    };
    let t2 = TaskRecord {
        id: "2".into(),
        run: None,
        title: "Reply to Sam with Thursday availability".into(),
        state: "done".into(),
        started_ms: now_ms - 5_400_000,
        ended_ms: Some(now_ms - 5_396_100),
        mode: "background".into(),
        notes: Vec::new(),
        steps: vec![
            step(
                "2a",
                "click 410 310",
                "Opened Reply compose box",
                StepStatus::Done,
                [105.0, 50.0, 580.0, 55.0, 190.0, 110.0],
                None,
            ),
            step(
                "2b",
                "type \"Thursday at 2 PM works\"",
                "Drafted reply",
                StepStatus::Done,
                [90.0, 45.0, 520.0, 110.0, 160.0, 95.0],
                None,
            ),
        ],
    };
    let t3 = TaskRecord {
        id: "3".into(),
        run: None,
        title: "Guide: export quarterly spreadsheet as PDF".into(),
        state: "stopped".into(),
        started_ms: now_ms - 90_000_000,
        ended_ms: Some(now_ms - 89_996_800),
        mode: "guide".into(),
        notes: vec!["Stopped by user before File > Export.".into()],
        steps: vec![
            step(
                "3a",
                "x-draw ring 42 52 28",
                "Pointed to File menu",
                StepStatus::Done,
                [95.0, 50.0, 440.0, 30.0, 60.0, 40.0],
                None,
            ),
            step(
                "3b",
                "click 48 210",
                "Stopped at Save dialog",
                StepStatus::Failed,
                [80.0, 45.0, 380.0, 40.0, 0.0, 0.0],
                None,
            ),
        ],
    };
    history.tasks = vec![t1, t2, t3];

    let mut memory = MemoryStore::new(std::path::PathBuf::from("voxis-shot-memory"));
    memory.contents.preferences.push(super::store::MemoryEntry {
        text: "Prefer concise replies".into(),
        at: "2026-12-18T00:00:00Z".into(),
    });
    memory.contents.tasks.push(super::store::MemoryEntry {
        text: "Open Outlook and archive newsletters".into(),
        at: "2026-12-18T00:00:00Z".into(),
    });

    let mut model = AppModel::new(settings, history, memory);
    model.now_ms = now_ms;
    model.status = ConnectionStatus::Connected;
    model.buddy_state = BuddyState::Waiting;
    model.countdown = 3;
    model.current = Some(current);
    model.answer = Some("Found 3 matching tickets from yesterday. Ready to review before posting.".into());
    model.saved_keys.insert("ANTHROPIC_API_KEY".into());
    model.saved_keys.insert("OPENAI_API_KEY".into());
    model.agent_accounts.insert(AgentCli::Codex, AgentAccount::SignedIn);
    model.agent_accounts.insert(AgentCli::Claude, AgentAccount::SignedIn);
    model
        .agent_accounts
        .insert(AgentCli::Antigravity, AgentAccount::Missing);
    model.audio_devices = vec!["Default System Microphone".into(), "USB Studio Mic (24 kHz)".into()];
    model.voices = vec!["Microsoft David Desktop".into(), "Microsoft Zira Desktop".into()];
    model.app_choices = vec![
        "Notepad".into(),
        "Microsoft Edge".into(),
        "Outlook".into(),
        "Slack".into(),
    ];
    model.app_notes = vec![(
        "Outlook".into(),
        "Always check the archive folder before deleting.".into(),
    )];
    model.readiness = Some(ReadinessStatus {
        version: 1,
        checked_at: "2026-12-18T00:00:00Z".into(),
        app_path: "C:\\Program Files\\Voxis\\voxis-app.exe".into(),
        capture_available: true,
        capture_status: "windows-graphics-capture".into(),
        is_elevated: false,
        microphone: crate::readiness_core::MicConsent::Allowed,
        mic_devices: vec!["Default System Microphone".into()],
        model_key: "ANTHROPIC_API_KEY".into(),
        provider: "Anthropic".into(),
        problems: Vec::new(),
    });
    model.history_selection = Some("1".into());
    model
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::store::HistoryStore;

    fn bare_model(provider: &str) -> AppModel {
        let settings = AppSettings {
            provider: provider.into(),
            model: String::new(),
            ..Default::default()
        };
        let history = HistoryStore::new(std::path::PathBuf::from("voxis-test-history.json"));
        let memory = MemoryStore::new(std::path::PathBuf::from("voxis-test-memory"));
        AppModel::new(settings, history, memory)
    }

    #[test]
    fn phase1_model_recipients_include_active_cloud_services_without_leaking() {
        // Local Ollama with all cloud keys saved, Live off -> 0 recipients, no grounder, no cloud STT.
        let mut local = bare_model("Local");
        local.saved_keys.extend(
            ["GEMINI_API_KEY", "OPENAI_API_KEY", "GROQ_API_KEY", "DEEPGRAM_API_KEY"]
                .into_iter()
                .map(str::to_string),
        );
        assert!(local.recipients().is_empty());
        assert_eq!(local.active_cloud_grounder(), None);
        assert_eq!(local.active_cloud_stt(), None);

        // OpenAI with Live off and voice_local on -> only OpenAI (never Google even if GEMINI_API_KEY saved).
        let mut openai_local_voice = bare_model("OpenAI");
        openai_local_voice.settings.voice_local = true;
        openai_local_voice.saved_keys.insert("OPENAI_API_KEY".into());
        openai_local_voice.saved_keys.insert("GEMINI_API_KEY".into());
        assert_eq!(openai_local_voice.recipients(), vec!["OpenAI"]);
        assert_eq!(openai_local_voice.active_cloud_grounder(), None);

        // Enabling Live requires Google consent BEFORE m.live turns true (via pending_disclosure_live).
        openai_local_voice.consent.accept(&["OpenAI".into()]);
        assert!(openai_local_voice.disclosure_accepted());
        openai_local_voice.pending_disclosure_live = true;
        assert_eq!(openai_local_voice.recipients(), vec!["OpenAI", "Google"]);
        assert_eq!(
            openai_local_voice.active_cloud_grounder(),
            Some("gemini:gemini-3.1-flash-lite")
        );
        assert!(!openai_local_voice.disclosure_accepted());

        // OpenAI planner + OpenAI Realtime Live must not activate Gemini grounder.
        openai_local_voice.settings.live_provider = "openai-realtime:gpt-realtime".into();
        assert_eq!(openai_local_voice.active_cloud_grounder(), None);
        assert_eq!(openai_local_voice.recipients(), vec!["OpenAI"]);

        // Anthropic planner + Groq cloud STT + OpenAI TTS discloses all three.
        let mut anthropic = bare_model("Anthropic");
        anthropic.settings.voice_engine = VoiceEngine::OpenAI;
        anthropic.settings.voice_on = true;
        anthropic.saved_keys.extend(
            ["ANTHROPIC_API_KEY", "GROQ_API_KEY", "OPENAI_API_KEY", "GEMINI_API_KEY"]
                .into_iter()
                .map(str::to_string),
        );
        assert_eq!(anthropic.recipients(), vec!["Anthropic", "Groq", "OpenAI"]);
    }
}
