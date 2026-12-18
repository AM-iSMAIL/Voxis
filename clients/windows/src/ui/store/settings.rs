//! User-persisted UI settings and hotkey configuration (`settings.json`).

use std::path::{Path, PathBuf};

use voxis_client_core::protocol::{DEFAULT_BRAIN_URL, Mode};
use voxis_client_core::safety::PointerTolerance;
use serde_json::{Map, Value, json};

use super::super::theme::buddy::CursorSpeed;
use super::{ModelChoice, ModelPicks, default_profile_dir, to_pretty_json, write_atomic_private};
use crate::hooks::{self, HotkeyBindings, HotkeySpec};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CaptureMode {
    #[default]
    Screen,
    App,
}

impl CaptureMode {
    pub fn as_str(self) -> &'static str {
        match self {
            CaptureMode::Screen => "screen",
            CaptureMode::App => "app",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "app" => CaptureMode::App,
            _ => CaptureMode::Screen,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VoiceEngine {
    #[default]
    System,
    OpenAI,
}

impl VoiceEngine {
    pub fn as_str(self) -> &'static str {
        match self {
            VoiceEngine::System => "system",
            VoiceEngine::OpenAI => "openai",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "openai" => VoiceEngine::OpenAI,
            _ => VoiceEngine::System,
        }
    }
}

pub const CLOUD_VOICES: &[&str] = &["alloy", "ash", "ballad", "coral", "echo", "sage", "shimmer", "verse"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompanionSettings {
    pub talk: String,
    pub stop: Option<String>,
    pub open: Option<String>,
    pub microphone_uid: Option<String>,
    pub memory_enabled: bool,
}

impl Default for CompanionSettings {
    fn default() -> Self {
        CompanionSettings {
            talk: "ctrl+alt+space".into(),
            stop: Some("ctrl+shift+esc".into()),
            open: Some("ctrl+shift+space".into()),
            microphone_uid: None,
            memory_enabled: true,
        }
    }
}

impl CompanionSettings {
    pub fn hotkey_bindings(&self) -> HotkeyBindings {
        HotkeyBindings {
            talk: HotkeySpec::parse(&self.talk).ok(),
            open: self.open.as_deref().and_then(|s| HotkeySpec::parse(s).ok()),
            stop: self.stop.as_deref().and_then(|s| HotkeySpec::parse(s).ok()),
        }
    }

    pub fn validate_shortcut(spec_str: &str, others: &[&str]) -> Result<HotkeySpec, String> {
        let trimmed = spec_str.trim();
        let spec = HotkeySpec::parse(trimmed)?;
        if spec.vk == hooks::VK_ESCAPE && spec.modifiers == 0 {
            return Err("Esc is kept for stopping: Esc twice always stops everything.".into());
        }
        let has_non_shift_mod = (spec.modifiers & (hooks::mods::CTRL | hooks::mods::ALT | hooks::mods::WIN)) != 0;
        let is_fn_key = (0x70..=0x87).contains(&spec.vk);
        if !has_non_shift_mod && !is_fn_key {
            return Err("Add Ctrl, Alt or Win so normal typing never triggers it.".into());
        }
        for other in others {
            if let Ok(o) = HotkeySpec::parse(other)
                && o == spec
            {
                return Err("This shortcut is already used by another Voxis action.".into());
            }
        }
        // Windows system shortcuts check
        if spec.modifiers == hooks::mods::ALT && spec.vk == 0x09 {
            return Err("Alt+Tab is used by Windows for switching windows.".into());
        }
        if spec.modifiers == hooks::mods::CTRL && spec.vk == 0x43 {
            return Err("Ctrl+C is used for Copy.".into());
        }
        if spec.modifiers == hooks::mods::CTRL && spec.vk == 0x56 {
            return Err("Ctrl+V is used for Paste.".into());
        }
        Ok(spec)
    }

    pub fn display_shortcut(s: &str) -> String {
        let parts: Vec<String> = s
            .split('+')
            .map(|t| {
                let low = t.trim().to_ascii_lowercase();
                match low.as_str() {
                    "ctrl" | "control" => "Ctrl".into(),
                    "alt" | "option" | "menu" => "Alt".into(),
                    "shift" => "Shift".into(),
                    "win" | "cmd" | "super" => "Win".into(),
                    "space" => "Space".into(),
                    "esc" | "escape" => "Esc".into(),
                    "return" | "enter" => "Enter".into(),
                    other => other.to_ascii_uppercase(),
                }
            })
            .collect();
        parts.join("+")
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct AppSettings {
    pub mode: Mode,
    pub brain_url: String,
    pub provider: String,
    pub model: String,
    pub provider_picked_for_me: bool,
    pub drive_consent: bool,
    pub confirm_risky: bool,
    pub countdown: u32,
    pub show_buddy: bool,
    pub follow_cursor: bool,
    pub ui_revision: u32,
    pub speed: f64,
    pub let_model_see_voxis: bool,
    pub drawing_on: bool,
    pub drawings_visible: bool,
    pub cursor_speed: CursorSpeed,
    pub onboarded: bool,
    pub onboarding_step: Option<String>,
    pub capture_mode: CaptureMode,
    pub capture_display: Option<u32>,
    pub private_app: String,
    pub disclosure_recipients: Option<Vec<String>>,
    pub auto_start_brain: bool,
    pub update_daily: bool,
    pub voice_local: bool,
    pub voice_language: String,
    pub speech_model: String,
    pub live_provider: String,
    pub voice_on: bool,
    pub voice_engine: VoiceEngine,
    pub voice_name: String,
    pub voice_rate: f64,
    pub pointer_tolerance: PointerTolerance,
    pub companion: CompanionSettings,
}

impl Default for AppSettings {
    fn default() -> Self {
        let default_provider = ModelChoice::default_provider().to_string();
        let default_model = ModelChoice::preselected_model(&default_provider, &ModelPicks::shared());
        AppSettings {
            mode: Mode::DryRun,
            brain_url: DEFAULT_BRAIN_URL.to_string(),
            provider: default_provider,
            model: default_model,
            provider_picked_for_me: true,
            drive_consent: false,
            confirm_risky: false,
            countdown: 3,
            show_buddy: false,
            follow_cursor: false,
            ui_revision: 4,
            speed: 0.5,
            let_model_see_voxis: false,
            drawing_on: true,
            drawings_visible: true,
            cursor_speed: CursorSpeed::Normal,
            onboarded: false,
            onboarding_step: None,
            capture_mode: CaptureMode::Screen,
            capture_display: None,
            private_app: String::new(),
            disclosure_recipients: None,
            auto_start_brain: true,
            update_daily: false,
            voice_local: false,
            voice_language: String::new(),
            speech_model: String::new(),
            live_provider: "gemini-live:gemini-4-live".into(),
            voice_on: true,
            voice_engine: VoiceEngine::System,
            voice_name: String::new(),
            voice_rate: 0.5,
            pointer_tolerance: PointerTolerance::Standard,
            companion: CompanionSettings::default(),
        }
    }
}

impl AppSettings {
    pub fn default_path() -> PathBuf {
        default_profile_dir().join("settings.json")
    }

    pub fn load() -> Self {
        Self::load_from(&Self::default_path())
    }

    pub fn load_from(path: &Path) -> Self {
        let Ok(raw) = std::fs::read_to_string(path) else {
            return Self::default();
        };
        Self::from_json_str(&raw).unwrap_or_default()
    }

    pub fn save(&self) -> Result<(), String> {
        self.save_to(&Self::default_path())
    }

    pub fn save_to(&self, path: &Path) -> Result<(), String> {
        write_atomic_private(path, &self.to_json_string(), true)
    }

    pub fn to_json_string(&self) -> String {
        let mut m = Map::new();
        m.insert("version".into(), json!(1));
        m.insert("mode".into(), json!(self.mode.as_str()));
        m.insert("brain_url".into(), json!(self.brain_url));
        m.insert("provider".into(), json!(self.provider));
        m.insert("model".into(), json!(self.model));
        m.insert("provider_picked_for_me".into(), json!(self.provider_picked_for_me));
        m.insert("drive_consent".into(), json!(self.drive_consent));
        m.insert("confirm_risky".into(), json!(self.confirm_risky));
        m.insert("countdown".into(), json!(self.countdown));
        m.insert("show_buddy".into(), json!(self.show_buddy));
        m.insert("follow_cursor".into(), json!(self.follow_cursor));
        m.insert("ui_revision".into(), json!(self.ui_revision));
        m.insert("speed".into(), json!(self.speed));
        m.insert("let_model_see_voxis".into(), json!(self.let_model_see_voxis));
        m.insert("drawing_on".into(), json!(self.drawing_on));
        m.insert("drawings_visible".into(), json!(self.drawings_visible));
        m.insert("cursor_speed".into(), json!(self.cursor_speed.as_str()));
        m.insert("onboarded".into(), json!(self.onboarded));
        if let Some(s) = &self.onboarding_step {
            m.insert("onboarding_step".into(), json!(s));
        }
        m.insert("capture_mode".into(), json!(self.capture_mode.as_str()));
        if let Some(d) = self.capture_display {
            m.insert("capture_display".into(), json!(d));
        }
        m.insert("private_app".into(), json!(self.private_app));
        if let Some(recs) = &self.disclosure_recipients {
            m.insert("disclosure_recipients".into(), json!(recs));
        }
        m.insert("auto_start_brain".into(), json!(self.auto_start_brain));
        m.insert("update_daily".into(), json!(self.update_daily));
        m.insert("voice_local".into(), json!(self.voice_local));
        m.insert("voice_language".into(), json!(self.voice_language));
        m.insert("speech_model".into(), json!(self.speech_model));
        m.insert("live_provider".into(), json!(self.live_provider));
        m.insert("voice_on".into(), json!(self.voice_on));
        m.insert("voice_engine".into(), json!(self.voice_engine.as_str()));
        m.insert("voice_name".into(), json!(self.voice_name));
        m.insert("voice_rate".into(), json!(self.voice_rate));
        m.insert(
            "pointer_tolerance".into(),
            json!(match self.pointer_tolerance {
                PointerTolerance::Sensitive => "sensitive",
                PointerTolerance::Standard => "standard",
                PointerTolerance::Assistive => "assistive",
            }),
        );
        let mut comp = Map::new();
        comp.insert("talk".into(), json!(self.companion.talk));
        comp.insert("stop".into(), json!(self.companion.stop));
        comp.insert("open".into(), json!(self.companion.open));
        if let Some(mic) = &self.companion.microphone_uid {
            comp.insert("microphone_uid".into(), json!(mic));
        }
        comp.insert("memory_enabled".into(), json!(self.companion.memory_enabled));
        m.insert("companion".into(), Value::Object(comp));
        to_pretty_json(&Value::Object(m))
    }

    pub fn from_json_str(raw: &str) -> Result<Self, String> {
        let v: Value = serde_json::from_str(raw).map_err(|e| format!("invalid settings JSON: {e}"))?;
        let mut s = Self::default();
        let existing_install = v.get("onboarded").and_then(Value::as_bool) == Some(true)
            || v.get("model").is_some()
            || v.get("disclosure_recipients").is_some();
        if let Some(m) = v.get("mode").and_then(Value::as_str).and_then(Mode::parse) {
            s.mode = m;
        }
        if let Some(u) = v.get("brain_url").and_then(Value::as_str) {
            s.brain_url = u.to_string();
        }
        if let Some(p) = v.get("provider").and_then(Value::as_str) {
            s.provider = p.to_string();
        }
        if let Some(m) = v.get("model").and_then(Value::as_str) {
            s.model = m.to_string();
        }
        s.provider_picked_for_me = v
            .get("provider_picked_for_me")
            .and_then(Value::as_bool)
            .unwrap_or(!existing_install);
        s.drive_consent = v.get("drive_consent").and_then(Value::as_bool).unwrap_or(false);
        if !s.drive_consent && s.mode == Mode::Drive {
            s.mode = Mode::Background;
        }
        s.confirm_risky = v.get("confirm_risky").and_then(Value::as_bool).unwrap_or(false);
        s.countdown = v
            .get("countdown")
            .and_then(Value::as_u64)
            .map(|c| c.clamp(1, 10) as u32)
            .unwrap_or(3);
        s.show_buddy = v.get("show_buddy").and_then(Value::as_bool).unwrap_or(false);
        let ui_rev = v.get("ui_revision").and_then(Value::as_u64).unwrap_or(1) as u32;
        s.follow_cursor = v.get("follow_cursor").and_then(Value::as_bool).unwrap_or(false);
        if ui_rev < 2 {
            s.follow_cursor = false;
        }
        if ui_rev < 3 && s.capture_mode == CaptureMode::Screen && s.mode == Mode::Background && s.drive_consent {
            s.mode = Mode::Drive;
        }
        if ui_rev < 4 {
            s.show_buddy = false;
            s.ui_revision = 4;
        } else {
            s.ui_revision = ui_rev;
        }
        s.speed = v
            .get("speed")
            .and_then(Value::as_f64)
            .map(|f| f.clamp(0.0, 1.0))
            .unwrap_or(0.5);
        s.let_model_see_voxis = v
            .get("let_model_see_voxis")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        s.drawing_on = v.get("drawing_on").and_then(Value::as_bool).unwrap_or(true);
        s.drawings_visible = v.get("drawings_visible").and_then(Value::as_bool).unwrap_or(true);
        if let Some(cs) = v.get("cursor_speed").and_then(Value::as_str) {
            s.cursor_speed = CursorSpeed::parse(cs);
        }
        s.onboarded = v.get("onboarded").and_then(Value::as_bool).unwrap_or(false);
        s.onboarding_step = v.get("onboarding_step").and_then(Value::as_str).map(str::to_string);
        if let Some(cm) = v.get("capture_mode").and_then(Value::as_str) {
            s.capture_mode = CaptureMode::parse(cm);
        }
        s.capture_display = v
            .get("capture_display")
            .and_then(Value::as_u64)
            .and_then(|d| u32::try_from(d).ok())
            .filter(|&d| d >= 1);
        if let Some(pa) = v.get("private_app").and_then(Value::as_str) {
            s.private_app = pa.to_string();
        }
        if let Some(arr) = v.get("disclosure_recipients").and_then(Value::as_array) {
            s.disclosure_recipients = Some(arr.iter().filter_map(|i| i.as_str().map(str::to_string)).collect());
        }
        s.auto_start_brain = v.get("auto_start_brain").and_then(Value::as_bool).unwrap_or(true);
        s.update_daily = v.get("update_daily").and_then(Value::as_bool).unwrap_or(false);
        s.voice_local = v.get("voice_local").and_then(Value::as_bool).unwrap_or(false);
        if let Some(vl) = v.get("voice_language").and_then(Value::as_str) {
            s.voice_language = vl.to_string();
        }
        if let Some(sm) = v.get("speech_model").and_then(Value::as_str) {
            s.speech_model = sm.to_string();
        }
        if let Some(lp) = v.get("live_provider").and_then(Value::as_str) {
            let trimmed = lp.trim();
            s.live_provider = if matches!(
                trimmed,
                "" | "gemini-live"
                    | "gemini-live:gemini-live-1"
                    | "gemini-live:gemini-2.5-flash-native-audio-preview-12-2025"
            ) {
                "gemini-live:gemini-4-live".into()
            } else {
                trimmed.to_string()
            };
        }
        s.voice_on = v.get("voice_on").and_then(Value::as_bool).unwrap_or(true);
        if let Some(ve) = v.get("voice_engine").and_then(Value::as_str) {
            s.voice_engine = VoiceEngine::parse(ve);
        }
        if let Some(vn) = v.get("voice_name").and_then(Value::as_str) {
            s.voice_name = vn.to_string();
        }
        s.voice_rate = v
            .get("voice_rate")
            .and_then(Value::as_f64)
            .map(|f| f.clamp(0.0, 1.0))
            .unwrap_or(0.5);
        if let Some(pt) = v.get("pointer_tolerance").and_then(Value::as_str) {
            s.pointer_tolerance = match pt {
                "sensitive" => PointerTolerance::Sensitive,
                "assistive" => PointerTolerance::Assistive,
                _ => PointerTolerance::Standard,
            };
        }
        if let Some(comp) = v.get("companion") {
            if let Some(t) = comp.get("talk").and_then(Value::as_str)
                && HotkeySpec::parse(t).is_ok()
            {
                s.companion.talk = t.to_string();
            }
            if let Some(st) = comp.get("stop") {
                s.companion.stop = st.as_str().filter(|x| HotkeySpec::parse(x).is_ok()).map(str::to_string);
            }
            if let Some(op) = comp.get("open") {
                s.companion.open = op.as_str().filter(|x| HotkeySpec::parse(x).is_ok()).map(str::to_string);
            }
            if let Some(mic) = comp.get("microphone_uid").and_then(Value::as_str) {
                s.companion.microphone_uid = Some(mic.to_string());
            }
            if let Some(me) = comp.get("memory_enabled").and_then(Value::as_bool) {
                s.companion.memory_enabled = me;
            }
        }
        Ok(s)
    }
}
