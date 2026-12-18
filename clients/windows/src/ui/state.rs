//! Pure UI/runtime state transitions extracted from `app_runtime.rs` so core
//! state-machine behavior can be exercised in deterministic integration and unit tests
//! without launching a Win32 message loop or hardware audio devices.

use std::time::{Duration, Instant};

use voxis_client_core::protocol::{BrainEvent, Mode, Speaker};

use super::model::{AppModel, ConnectionStatus, DemoPhase, FirstLookPhase, KeyCheckPhase, UiCommand};
use super::overlay::OverlayUiEvent;
use super::store::{
    APP_VERSION, CompanionSettings, KeyVerdict, ModelChoice, ModelPicks, ModelProbeResult, PROVIDERS, provider_by_name,
    should_remember_task,
};
use super::theme::BuddyState;
use crate::updater_core::{CheckStatus, DownloadedAsset};

pub const HANDS_FREE_ACTIVE_DETAIL: &str = "Hands-free voice loop active — speak anytime";

/// Tracks hands-free voice-loop fallback & VAD state across UI/brain ticks.
#[derive(Debug, Clone)]
pub struct VoiceLiveTracker {
    pub live_wanted: bool,
    pub voice_live_fallback: bool,
    pub voice_live_recording: bool,
    pub voice_live_heard_speech: bool,
    pub voice_live_speech_streak: u8,
    pub voice_live_last_sound: Option<Instant>,
    pub voice_live_started_at: Option<Instant>,
    pub voice_live_cooldown_until: Option<Instant>,
    pub voice_live_noise_floor: f32,
    pub voice_live_was_speaking: bool,
}

impl Default for VoiceLiveTracker {
    fn default() -> Self {
        Self {
            live_wanted: false,
            voice_live_fallback: false,
            voice_live_recording: false,
            voice_live_heard_speech: false,
            voice_live_speech_streak: 0,
            voice_live_last_sound: None,
            voice_live_started_at: None,
            voice_live_cooldown_until: None,
            voice_live_noise_floor: 0.008,
            voice_live_was_speaking: false,
        }
    }
}

/// Side effects emitted by a single [`VoiceLiveTracker::step_vad`] tick.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VadTickOutcome {
    pub dirty: bool,
    pub begin_talk: bool,
    pub end_talk: bool,
}

impl VoiceLiveTracker {
    /// Clears hands-free fallback & active capture flags while keeping `live_wanted`
    /// and the calibrated `voice_live_noise_floor`.
    pub fn clear_fallback(&mut self) {
        self.voice_live_fallback = false;
        self.voice_live_recording = false;
        self.voice_live_heard_speech = false;
        self.voice_live_speech_streak = 0;
        self.voice_live_last_sound = None;
        self.voice_live_started_at = None;
        self.voice_live_cooldown_until = None;
        self.voice_live_was_speaking = false;
    }

    /// Clears per-utterance capture flags when manual push-to-talk stops listening.
    pub fn reset_listening_capture(&mut self) {
        self.voice_live_recording = false;
        self.voice_live_heard_speech = false;
        self.voice_live_speech_streak = 0;
        self.voice_live_last_sound = None;
    }

    /// Stops all live / hands-free voice tracking (used on StopTask).
    pub fn stop_all(&mut self) {
        self.live_wanted = false;
        self.clear_fallback();
    }

    /// Pushes `voice_live_cooldown_until` out to at least `min_until`.
    pub fn bump_cooldown_at_least(&mut self, min_until: Instant) {
        self.voice_live_cooldown_until = Some(
            self.voice_live_cooldown_until
                .map(|prev| prev.max(min_until))
                .unwrap_or(min_until),
        );
    }

    /// Transitions into the hands-free voice fallback loop when `live_wanted` is set.
    /// Returns `true` if fallback was engaged.
    pub fn engage_fallback(&mut self, model: &mut AppModel) -> bool {
        if !self.live_wanted {
            return false;
        }
        if !self.voice_live_fallback {
            self.clear_fallback();
            self.voice_live_fallback = true;
        }
        model.live = true;
        model.live_detail = Some(HANDS_FREE_ACTIVE_DETAIL.into());
        model.answer_is_problem = false;
        true
    }

    /// Advances the hands-free fallback VAD state machine using caller-supplied
    /// TTS-speaking status, current timestamp, and lazy mic RMS reader.
    pub fn step_vad(
        &mut self,
        model: &mut AppModel,
        speaking: bool,
        now: Instant,
        mic_rms: impl FnOnce() -> f32,
    ) -> VadTickOutcome {
        let mut out = VadTickOutcome::default();
        if !self.live_wanted || !self.voice_live_fallback {
            return out;
        }
        if model.status != ConnectionStatus::Connected {
            return out;
        }

        if !self.voice_live_recording {
            if speaking {
                self.voice_live_was_speaking = true;
                return out;
            }
            if self.voice_live_was_speaking {
                self.voice_live_was_speaking = false;
                self.voice_live_cooldown_until = Some(now + Duration::from_millis(250));
                if model.current.is_none() {
                    model.live_detail = Some(HANDS_FREE_ACTIVE_DETAIL.into());
                    out.dirty = true;
                }
                return out;
            }
            if model.current.is_some() || model.listening {
                return out;
            }
            if let Some(until) = self.voice_live_cooldown_until
                && now < until
            {
                return out;
            }
            self.voice_live_recording = true;
            self.voice_live_heard_speech = false;
            self.voice_live_speech_streak = 0;
            self.voice_live_last_sound = None;
            self.voice_live_started_at = Some(now);
            model.listening = true;
            model.live = true;
            model.live_detail = Some("Hands-free voice loop — listening".into());
            out.dirty = true;
            out.begin_talk = true;
            return out;
        }

        if speaking && !self.voice_live_heard_speech {
            self.voice_live_speech_streak = 0;
            self.voice_live_was_speaking = true;
            return out;
        }
        let rms = mic_rms();
        let lvl = (rms as f64).clamp(0.0, 1.0);
        if (model.mic_level - lvl).abs() > 0.015 {
            model.mic_level = lvl;
            out.dirty = true;
        }
        if !self.voice_live_heard_speech && rms < 0.06 {
            self.voice_live_noise_floor = self.voice_live_noise_floor * 0.90 + rms * 0.10;
        }
        let thresh = (self.voice_live_noise_floor * 3.2).clamp(0.024, 0.080);
        if rms > thresh {
            self.voice_live_speech_streak = self.voice_live_speech_streak.saturating_add(1);
            if !self.voice_live_heard_speech && self.voice_live_speech_streak >= 2 {
                self.voice_live_heard_speech = true;
                model.live_detail = Some("Listening (hearing speech)...".into());
                out.dirty = true;
            }
            if self.voice_live_heard_speech {
                self.voice_live_last_sound = Some(now);
            }
        } else if !self.voice_live_heard_speech {
            self.voice_live_speech_streak = 0;
        }

        let silence_done = self.voice_live_heard_speech
            && self
                .voice_live_last_sound
                .is_some_and(|last| now.duration_since(last) >= Duration::from_millis(240));
        let max_utterance_done = self.voice_live_heard_speech
            && self
                .voice_live_started_at
                .is_some_and(|st| now.duration_since(st) >= Duration::from_secs(12));

        if silence_done || max_utterance_done {
            self.voice_live_recording = false;
            self.voice_live_heard_speech = false;
            self.voice_live_speech_streak = 0;
            self.voice_live_last_sound = None;
            self.voice_live_started_at = None;
            self.voice_live_cooldown_until = Some(now + Duration::from_millis(60));
            model.listening = false;
            model.mic_level = 0.0;
            model.live_detail = Some("Thinking...".into());
            out.dirty = true;
            out.end_talk = true;
        }
        out
    }
}

/// Side effects requested by [`apply_overlay_ui_event`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OverlayEventEffects {
    pub dirty: bool,
    pub save_memory: bool,
    pub engage_fallback: bool,
    pub stop_task: bool,
    pub insert_answer: Option<String>,
}

/// Applies an overlay event to [`AppModel`] and [`VoiceLiveTracker`].
pub fn apply_overlay_ui_event(
    model: &mut AppModel,
    live: &mut VoiceLiveTracker,
    ev: OverlayUiEvent,
    now_ms: i64,
) -> OverlayEventEffects {
    let mut effects = OverlayEventEffects::default();
    match ev {
        OverlayUiEvent::Label(lbl) => {
            model.buddy_state = BuddyState::from_label(&lbl.label);
            model.activity_word = Some(lbl.label);
            effects.dirty = true;
        }
        OverlayUiEvent::Say(txt) => {
            model.answer = Some(txt);
            model.answer_is_problem = false;
            model.answer_note = None;
            effects.dirty = true;
        }
        OverlayUiEvent::TaskUpdated(tu) => {
            let mode_str = model.effective_mode().as_str().to_string();
            model.now_ms = now_ms;
            model.history.update_task(&tu, None, &mode_str, now_ms);
            let tid_raw = tu.task_id.to_string();
            let run_key = format!("/{}", tid_raw.trim_matches('"'));
            if tu.state == "active" {
                model.current = model
                    .history
                    .tasks
                    .iter()
                    .find(|t| t.run.as_deref() == Some(&run_key))
                    .cloned();
            } else if model
                .current
                .as_ref()
                .is_some_and(|c| c.run.as_deref() == Some(&run_key))
            {
                model.current = None;
            }
            if should_remember_task(&tu, model.settings.companion.memory_enabled, false) {
                model.memory.record(&tu.title);
                effects.save_memory = true;
            }
            effects.dirty = true;
        }
        OverlayUiEvent::ClockReport(cr) => {
            model.history.apply_clock(&cr, None);
            if let Some(cur) = &mut model.current
                && let Some(step) = cur.steps.iter_mut().find(|s| s.id == cr.cmd_id)
            {
                step.apply_clock_report(&cr);
            }
            effects.dirty = true;
        }
        OverlayUiEvent::LiveState(ls) => {
            if live.live_wanted && !ls.on {
                if ls.error.is_some() {
                    model.live = true;
                    effects.engage_fallback = true;
                    effects.dirty = true;
                }
                return effects;
            }
            if ls.on {
                live.voice_live_fallback = false;
            }
            model.live = ls.on;
            if !ls.on {
                model.listening = false;
                model.mic_level = 0.0;
            }
            model.live_detail = ls.error;
            effects.dirty = true;
        }
        OverlayUiEvent::LiveTranscript(lt) => {
            model.live_detail = Some(lt.text);
            effects.dirty = true;
        }
        OverlayUiEvent::ConfirmRequest(req) => {
            model.countdown = req.countdown_s.ceil().max(1.0) as u32;
            effects.dirty = true;
        }
        OverlayUiEvent::ConfirmReply(_) => {
            effects.dirty = true;
        }
        OverlayUiEvent::StopRequested => {
            effects.stop_task = true;
            effects.dirty = true;
        }
        OverlayUiEvent::InsertAnswerRequested(txt) => {
            effects.insert_answer = Some(txt);
        }
    }
    effects
}

/// Side effects requested by [`apply_brain_event`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BrainEventEffects {
    pub save_history: bool,
    pub yield_for_guide: Option<bool>,
    pub engage_fallback: bool,
    pub clear_overlay_live: bool,
}

/// Clears transient `"Thinking..."` placeholders once Live/task activity finishes or fails.
fn clear_thinking_state(model: &mut AppModel, live: &VoiceLiveTracker) {
    if model.live_detail.as_deref() == Some("Thinking...") {
        model.live_detail = if live.voice_live_fallback {
            Some(HANDS_FREE_ACTIVE_DETAIL.into())
        } else {
            None
        };
    }
    if let Some(trimmed) = model
        .answer
        .as_deref()
        .and_then(|a| a.strip_suffix("\n\nThinking..."))
        .map(str::to_string)
    {
        model.answer = Some(trimmed);
    }
}

/// Applies an incoming protocol [`BrainEvent`] to [`AppModel`] and [`VoiceLiveTracker`].
pub fn apply_brain_event(
    model: &mut AppModel,
    live: &mut VoiceLiveTracker,
    ev: BrainEvent,
    voice_is_speaking: bool,
    now: Instant,
    now_ms: i64,
) -> BrainEventEffects {
    let mut effects = BrainEventEffects::default();
    model.now_ms = now_ms;
    match ev {
        BrainEvent::SessionCreated(_) => {
            model.session_count += 1;
        }
        BrainEvent::TaskUpdated(tu) => {
            let mode_str = model.effective_mode().as_str().to_string();
            model.history.update_task(&tu, None, &mode_str, now_ms);
            let tid_raw = tu.task_id.to_string();
            let run_key = format!("/{}", tid_raw.trim_matches('"'));
            if tu.state == "active" {
                model.current = model
                    .history
                    .tasks
                    .iter()
                    .find(|t| t.run.as_deref() == Some(&run_key))
                    .cloned();
            } else {
                if model
                    .current
                    .as_ref()
                    .is_some_and(|c| c.run.as_deref() == Some(&run_key))
                {
                    model.current = None;
                }
                if model.demo == DemoPhase::Running {
                    let planned = model
                        .history
                        .tasks
                        .iter()
                        .find(|t| t.run.as_deref() == Some(&run_key))
                        .map(|t| t.steps.len())
                        .unwrap_or(0);
                    let said = tu.notes.as_ref().and_then(|v| v.last().cloned());
                    model.demo = DemoPhase::Done { planned, said };
                }
                if model.first_look == FirstLookPhase::Running {
                    model.first_look = FirstLookPhase::Done { ms: Some(120) };
                }
                if live.voice_live_fallback {
                    live.bump_cooldown_at_least(now + Duration::from_millis(250));
                    if !voice_is_speaking {
                        model.live_detail = Some(HANDS_FREE_ACTIVE_DETAIL.into());
                    }
                }
                clear_thinking_state(model, live);
            }
            effects.save_history = true;
        }
        BrainEvent::ClockReport(cr) => {
            model.history.apply_clock(&cr, None);
        }
        BrainEvent::Say(s) => {
            if live.voice_live_fallback && model.settings.voice_on {
                live.voice_live_was_speaking = true;
                live.bump_cooldown_at_least(now + Duration::from_millis(250));
            }
            model.answer = Some(s.text);
            model.answer_is_problem = false;
        }
        BrainEvent::Label(lbl) => {
            model.buddy_state = BuddyState::from_label(&lbl.label);
            if lbl.label == "Listening" {
                clear_thinking_state(model, live);
            }
            model.activity_word = Some(lbl.label);
        }
        BrainEvent::Commands(cmds) => {
            let eff_mode = model.effective_mode();
            // Drive (and active Live) yield via BgMsg::YieldForCommands + SessionReq::YieldAck
            // so desktop input cannot run before the window hides/minimizes. Guide still yields
            // locally without blocking the worker when Live is off.
            let needs_guide_yield = eff_mode == Mode::Guide
                && !model.live
                && cmds.cmds.iter().any(|c| command_needs_desktop_yield(&c.line));
            if needs_guide_yield {
                effects.yield_for_guide = Some(cmds.cmds.iter().any(|c| command_is_open(&c.line)));
            }
        }
        BrainEvent::LiveState(ls) => {
            if ls.on {
                live.voice_live_fallback = false;
                model.live = true;
                model.live_detail = ls.error;
            } else if live.live_wanted && ls.error.is_some() {
                effects.engage_fallback = true;
            } else if live.live_wanted {
                // Transient stop/reconnect state before native Live connects: keep UI in Starting state.
            } else if let Some(err) = ls.error {
                model.live = false;
                model.listening = false;
                model.mic_level = 0.0;
                let msg = format_live_fallback_message(&err, &model.settings.companion.talk);
                model.live_detail = Some(msg.clone());
                model.answer = Some(msg);
                model.answer_is_problem = true;
                effects.clear_overlay_live = true;
            } else {
                model.live = false;
                model.listening = false;
                model.mic_level = 0.0;
                model.live_detail = None;
                effects.clear_overlay_live = true;
            }
        }
        BrainEvent::LiveTranscript(lt) => match lt.role {
            Speaker::User => {
                let heard = format!("You: \"{}\"", lt.text);
                model.live_detail = Some(heard.clone());
                model.answer = Some(format!("{heard}\n\nThinking..."));
                model.answer_is_problem = false;
            }
            Speaker::Agent => {
                model.live_detail = Some(lt.text.clone());
                model.answer = Some(lt.text);
                model.answer_is_problem = false;
            }
        },
        BrainEvent::LiveActivity(la) => {
            if la.who == Speaker::Agent && la.interrupted == Some(true) {
                model.live_detail = Some("Listening...".into());
            }
        }
        BrainEvent::Error(e) => {
            let quiet_mic_miss = live.voice_live_fallback
                && live.live_wanted
                && (e.message.contains("No speech heard") || e.message.contains("No audio"));
            if quiet_mic_miss {
                model.live = true;
                live.voice_live_cooldown_until = Some(now + Duration::from_millis(100));
                model.live_detail = Some(HANDS_FREE_ACTIVE_DETAIL.into());
            } else {
                if live.voice_live_fallback && live.live_wanted {
                    model.live = true;
                    live.voice_live_cooldown_until = Some(now + Duration::from_millis(600));
                }
                clear_thinking_state(model, live);
                model.answer = Some(e.message.clone());
                model.answer_is_problem = true;
                if model.demo == DemoPhase::Running {
                    model.demo = DemoPhase::Failed(e.message.clone());
                }
                if model.first_look == FirstLookPhase::Running {
                    model.first_look = FirstLookPhase::Failed(e.message);
                }
            }
        }
        _ => {}
    }
    effects
}

/// Applies connection status changes (`BgMsg::StatusChanged`).
pub fn apply_status_changed(model: &mut AppModel, st: ConnectionStatus, note: Option<String>) {
    model.status = st;
    model.brain_note = note;
    if let ConnectionStatus::Unreachable(err_msg) = model.status.clone() {
        model.answer = Some(err_msg.clone());
        model.answer_is_problem = true;
        model.current = None;
        if model.demo == DemoPhase::Running {
            model.demo = DemoPhase::Failed(err_msg);
        }
    }
}

/// Side effects requested by [`apply_live_error`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LiveErrorEffects {
    pub engage_fallback: bool,
    pub clear_overlay_live: bool,
}

/// Applies a local/session Live error (`BgMsg::LiveError`).
pub fn apply_live_error(model: &mut AppModel, live: &VoiceLiveTracker, err: &str) -> LiveErrorEffects {
    if live.live_wanted {
        LiveErrorEffects {
            engage_fallback: true,
            clear_overlay_live: false,
        }
    } else {
        model.live = false;
        model.listening = false;
        model.mic_level = 0.0;
        let msg = format_live_fallback_message(err, &model.settings.companion.talk);
        model.live_detail = Some(msg.clone());
        model.answer = Some(msg);
        model.answer_is_problem = true;
        LiveErrorEffects {
            engage_fallback: false,
            clear_overlay_live: true,
        }
    }
}

/// Side effects requested by [`apply_key_checked`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KeyCheckEffects {
    pub save_settings: bool,
    pub reconnect_brain: bool,
    pub probe_provider: Option<String>,
}

/// Applies the result of saving/checking an API key (`BgMsg::KeyChecked`).
pub fn apply_key_checked(model: &mut AppModel, account: &str, verdict: KeyVerdict, saved: bool) -> KeyCheckEffects {
    let mut effects = KeyCheckEffects::default();
    model.onboarding_key_check = KeyCheckPhase::Done(verdict);
    model.settings_key_check = KeyCheckPhase::Done(verdict);
    if saved {
        model.saved_keys.insert(account.to_string());
        if let Some(next_p) = ModelChoice::provider_after_saving_key(&model.settings.provider, account) {
            model.settings.provider = next_p.to_string();
            let next_m = ModelChoice::preselected_model(next_p, &ModelPicks::shared());
            model.settings.model = next_m.clone();
            model.settings_model_field.set_text(&next_m);
        }
        effects.save_settings = true;
        if (model.disclosure_accepted() || model.status == ConnectionStatus::Connected) && !model.onboarding_open {
            effects.reconnect_brain = true;
        }
        effects.probe_provider = if provider_by_name(&model.settings.provider).key_account == Some(account) {
            Some(model.settings.provider.clone())
        } else {
            PROVIDERS
                .iter()
                .find(|p| p.key_account == Some(account))
                .map(|p| p.name.to_string())
        };
    }
    effects
}

/// Side effects requested by [`apply_models_detected`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ModelsDetectedEffects {
    pub save_settings: bool,
    pub reconnect_brain: bool,
}

/// Applies detected provider models (`BgMsg::ModelsDetected`).
pub fn apply_models_detected(
    model: &mut AppModel,
    provider: &str,
    result: Result<ModelProbeResult, String>,
) -> ModelsDetectedEffects {
    let mut effects = ModelsDetectedEffects::default();
    model.probing_models = false;
    match result {
        Ok(res) => {
            model
                .detected_models
                .insert(provider.to_string(), res.available_models.clone());
            model.model_probe_note = Some(res.note.clone());
            let cur_is_target = model.settings.provider.eq_ignore_ascii_case(provider)
                || provider_by_name(&model.settings.provider).scripted();
            if cur_is_target {
                if provider_by_name(&model.settings.provider).scripted() {
                    model.settings.provider = provider.to_string();
                }
                if !res.best_model.is_empty() {
                    model.settings.model = res.best_model.clone();
                    model.settings_model_field.set_text(&res.best_model);
                }
                effects.save_settings = true;
                if model.status == ConnectionStatus::Connected {
                    effects.reconnect_brain = true;
                }
            }
        }
        Err(err) => {
            model.model_probe_note = Some(format!("Model auto-detect failed: {err}"));
        }
    }
    effects
}

/// Applies the result of an update check (`BgMsg::UpdateChecked`).
pub fn apply_update_checked(model: &mut AppModel, st: CheckStatus) {
    model.update.checking = false;
    model.update.staged_path = None;
    match st {
        CheckStatus::Available { version, notes_url, .. } => {
            model.update.menu_title = format!("Update to {version}...");
            model.update.banner_note = Some(format!("Voxis {version} is available."));
            model.update.notes_url = Some(notes_url);
            model.update.latest_version = Some(version);
            model.update.status_line = model.update.banner_note.clone().unwrap_or_default();
        }
        CheckStatus::UpToDate => {
            model.update.menu_title = "Check for Updates...".into();
            model.update.latest_version = None;
            model.update.status_line = format!("Voxis {APP_VERSION} is up to date.");
        }
        CheckStatus::NoKey(why) | CheckStatus::NoBuild(why) | CheckStatus::Error(why) => {
            model.update.menu_title = "Check for Updates...".into();
            model.update.latest_version = None;
            model.update.status_line = why;
        }
    }
}

/// Applies the result of staging & verifying a downloaded update (`BgMsg::UpdateStaged`).
pub fn apply_update_staged(model: &mut AppModel, res: Result<DownloadedAsset, String>) {
    model.update.checking = false;
    match res {
        Ok(asset) => {
            let fname = asset
                .path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("installer")
                .to_string();
            model.update.staged_path = Some(asset.path.clone());
            model.update.menu_title = format!("Staged {fname}");
            model.update.banner_note = Some(format!(
                "Voxis {} verified and staged: {}",
                asset.version,
                asset.path.display()
            ));
            model.update.status_line = format!("Verified update {} ready at {}", asset.version, asset.path.display());
        }
        Err(err) => {
            model.update.staged_path = None;
            model.update.menu_title = "Check for Updates...".into();
            model.update.status_line = err.clone();
            model.update.banner_note = Some(format!("Update refused: {err}"));
        }
    }
}

/// Side effects requested by [`apply_disclosure_choice`].
#[derive(Debug, Clone, Default)]
pub struct DisclosureChoiceEffects {
    pub save_settings: bool,
    pub resume_command: Option<UiCommand>,
}

/// Accepts or dismisses the active privacy disclosure modal and resolves any queued command.
pub fn apply_disclosure_choice(
    model: &mut AppModel,
    pending: &mut Option<UiCommand>,
    accepted: bool,
) -> DisclosureChoiceEffects {
    if accepted {
        let rec = model.recipients();
        model.consent.accept(&rec);
        model.settings.disclosure_recipients = model.consent.stored();
        model.disclosure_open = false;
        model.pending_disclosure_live = false;
        DisclosureChoiceEffects {
            save_settings: true,
            resume_command: pending.take(),
        }
    } else {
        *pending = None;
        model.pending_disclosure_live = false;
        model.disclosure_open = false;
        DisclosureChoiceEffects {
            save_settings: false,
            resume_command: None,
        }
    }
}

pub fn push_bounded_log(buf: &mut Vec<String>, line: String, cap: usize) {
    buf.push(line);
    if buf.len() > cap {
        let drop_n = buf.len() - cap;
        buf.drain(..drop_n);
    }
}

pub fn command_is_open(line: &str) -> bool {
    line.split_whitespace()
        .next()
        .is_some_and(|v| v.eq_ignore_ascii_case("open"))
}

pub fn command_needs_desktop_yield(line: &str) -> bool {
    let Some(verb) = line.split_whitespace().next() else {
        return false;
    };
    matches!(
        verb.to_ascii_lowercase().as_str(),
        "click"
            | "double-click"
            | "double"
            | "triple-click"
            | "triple"
            | "right-click"
            | "middle-click"
            | "drag"
            | "scroll"
            | "move"
            | "type"
            | "key"
            | "hold"
            | "release"
            | "press"
            | "hotkey"
    )
}

pub fn format_live_fallback_message(err: &str, talk_shortcut: &str) -> String {
    let talk = CompanionSettings::display_shortcut(talk_shortcut);
    let low = err.to_ascii_lowercase();
    if low.contains("bidigeneratecontent")
        || low.contains("not found for api version")
        || low.contains("not supported for bidi")
        || low.contains("1008")
    {
        format!(
            "Live audio streaming is unavailable on this Gemini tier/model. Switched back to regular voice — hold {talk} to talk or type below."
        )
    } else if low.contains("api key") || low.contains("no gemini") || low.contains("no openai") {
        format!(
            "Live mode needs a valid API key in Settings > Models. You can still hold {talk} to talk or type below."
        )
    } else {
        format!("Live mode unavailable: {err}. You can still hold {talk} to talk or type below.")
    }
}
