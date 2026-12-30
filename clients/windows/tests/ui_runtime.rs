//! Integration tests for Windows UI runtime state transitions, disclosure consent,
//! persistence stores, updater verification, and Direct2D offscreen rendering.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use serde_json::json;
use voxis_client_core::protocol::{
    BrainEvent, ClockReport, Commands, ConfirmReply, ConfirmRequest, ErrorEvent, LabelUpdated, LiveActivity, LiveState,
    LiveTranscript, Mode, Say, SessionCreated, Speaker, TaskUpdated, WireCommand,
};
use voxis_windows::ui::command_box::{handle_command_box_event, render_command_box_surface};
use voxis_windows::ui::controls::{ViewEvent, render_offscreen};
use voxis_windows::ui::model::{
    ActiveField, AppModel, ConnectionStatus, DemoPhase, FirstLookPhase, KeyCheckPhase, SettingsTab, UiCommand,
};
use voxis_windows::ui::onboarding::{
    DISCLOSURE_HEIGHT, DISCLOSURE_WIDTH, handle_disclosure_event, paint_disclosure_dialog, render_onboarding_surface,
};
use voxis_windows::ui::overlay::OverlayUiEvent;
use voxis_windows::ui::render::{D2DEngine, HitMap};
use voxis_windows::ui::settings::{handle_settings_event, render_settings_surface};
use voxis_windows::ui::state::{
    HANDS_FREE_ACTIVE_DETAIL, VoiceLiveTracker, apply_brain_event, apply_disclosure_choice, apply_key_checked,
    apply_live_error, apply_models_detected, apply_overlay_ui_event, apply_status_changed, apply_update_checked,
    apply_update_staged,
};
use voxis_windows::ui::store::{AppSettings, HistoryStore, KeyVerdict, MemoryStore, ModelProbeResult, OnboardingStep};
use voxis_windows::ui::theme::{BuddyState, Palette};
use voxis_windows::updater_core::{CheckStatus, DownloadedAsset, sha256_hex};
use voxis_windows::win;
use voxis_windows::win::updater::verify_staged_download;

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("voxis-ui-runtime-{label}-{}-{id}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("create temp test dir");
        Self { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn isolated_model(dir: &TempDir) -> AppModel {
    let settings = AppSettings::load_from(&dir.path.join("settings.json"));
    let history = HistoryStore::new(dir.path.join("history.json"));
    let memory = MemoryStore::new(dir.path.join("memory"));
    AppModel::new(settings, history, memory)
}

#[test]
fn live_disclosure_gating_tracks_cloud_recipients_and_accept_dismiss() {
    let dir = TempDir::new("disclosure");
    let mut model = isolated_model(&dir);
    model.settings.provider = "OpenAI".into();
    model.settings.model = "gpt-5".into();
    model.settings.voice_local = false;
    model.saved_keys.insert("OPENAI_API_KEY".into());
    model.saved_keys.insert("GEMINI_API_KEY".into());
    model.disclosure_open = true;
    model.pending_disclosure_live = true;

    let recs = model.recipients();
    assert!(recs.iter().any(|r| r == "OpenAI"), "missing planner company: {recs:?}");
    assert!(recs.iter().any(|r| r == "Google"), "missing grounder company: {recs:?}");
    assert!(!model.disclosure_accepted());

    // Dismissing disclosure clears pending command and leaves consent unset.
    let mut pending = Some(UiCommand::SetLive(true));
    assert!(handle_disclosure_event(&mut model, &ViewEvent::Closed));
    assert_eq!(model.commands.pop(), Some(UiCommand::DismissDisclosure));
    let dismissed = apply_disclosure_choice(&mut model, &mut pending, false);
    assert!(!dismissed.save_settings);
    assert!(dismissed.resume_command.is_none());
    assert!(pending.is_none());
    assert!(!model.disclosure_open);
    assert!(!model.pending_disclosure_live);
    assert!(!model.disclosure_accepted());

    // Accepting disclosure records recipients, resumes SetLive(true), and persists.
    pending = Some(UiCommand::SetLive(true));
    model.disclosure_open = true;
    model.pending_disclosure_live = true;
    assert!(handle_disclosure_event(
        &mut model,
        &ViewEvent::Click {
            id: "disc_accept",
            arg: String::new(),
            x_dip: 10.0,
            y_dip: 10.0,
        },
    ));
    assert_eq!(model.commands.pop(), Some(UiCommand::AcceptDisclosure));
    let accepted = apply_disclosure_choice(&mut model, &mut pending, true);
    assert!(accepted.save_settings);
    assert_eq!(accepted.resume_command, Some(UiCommand::SetLive(true)));
    assert!(model.disclosure_accepted());
    assert!(!model.disclosure_open);

    let settings_path = dir.path.join("settings.json");
    model.settings.save_to(&settings_path).expect("save settings");
    let reloaded = AppSettings::load_from(&settings_path);
    assert_eq!(reloaded.disclosure_recipients, model.settings.disclosure_recipients);
}

#[test]
fn brain_event_transitions_update_history_guide_yield_and_live_fallback() {
    let dir = TempDir::new("brain");
    let mut model = isolated_model(&dir);
    let mut live = VoiceLiveTracker::default();
    let now = Instant::now();

    apply_status_changed(&mut model, ConnectionStatus::Connected, Some("ready".into()));
    assert_eq!(model.status, ConnectionStatus::Connected);

    // Session start + active task + clock report + completion.
    let _ = apply_brain_event(
        &mut model,
        &mut live,
        BrainEvent::SessionCreated(SessionCreated {
            session: "s-1".into(),
            brain: "test".into(),
            provider: Some("gemini".into()),
            decider: Some("gemini-3-flash-preview".into()),
            stt: None,
            routines: Some(true),
            owner_proof: None,
            voice_local: None,
        }),
        false,
        now,
        1_000,
    );
    assert_eq!(model.session_count, 1);

    model.demo = DemoPhase::Running;
    model.first_look = FirstLookPhase::Running;
    let ef_active = apply_brain_event(
        &mut model,
        &mut live,
        BrainEvent::TaskUpdated(TaskUpdated {
            task_id: json!(42),
            state: "active".into(),
            title: "Open calculator".into(),
            notes: None,
            routine: None,
            origin: Some("user".into()),
        }),
        false,
        now,
        1_100,
    );
    assert!(ef_active.save_history);
    assert_eq!(
        model.current.as_ref().map(|t| t.title.as_str()),
        Some("Open calculator")
    );

    let ef_done = apply_brain_event(
        &mut model,
        &mut live,
        BrainEvent::TaskUpdated(TaskUpdated {
            task_id: json!(42),
            state: "done".into(),
            title: "Open calculator".into(),
            notes: Some(vec!["opened calc".into()]),
            routine: None,
            origin: Some("user".into()),
        }),
        false,
        now,
        1_500,
    );
    assert!(ef_done.save_history);
    assert!(model.current.is_none());
    assert_eq!(
        model.demo,
        DemoPhase::Done {
            planned: 0,
            said: Some("opened calc".into())
        }
    );
    assert_eq!(model.first_look, FirstLookPhase::Done { ms: Some(120) });

    model.history.save().expect("save history");
    let reloaded_history = HistoryStore::new(dir.path.join("history.json"));
    assert_eq!(reloaded_history.tasks.len(), 1);
    assert_eq!(reloaded_history.tasks[0].title, "Open calculator");

    // Say & ClockReport updates.
    let _ = apply_brain_event(
        &mut model,
        &mut live,
        BrainEvent::Say(Say {
            text: "Opened Calculator.".into(),
        }),
        false,
        now,
        1_550,
    );
    assert_eq!(model.answer.as_deref(), Some("Opened Calculator."));
    assert!(!model.answer_is_problem);
    let _ = apply_brain_event(
        &mut model,
        &mut live,
        BrainEvent::ClockReport(ClockReport {
            cmd_id: "c1".into(),
            obs: Some(8.0),
            ..Default::default()
        }),
        false,
        now,
        1_560,
    );
    let _ = apply_brain_event(
        &mut model,
        &mut live,
        BrainEvent::LiveActivity(LiveActivity {
            who: Speaker::Agent,
            active: false,
            interrupted: Some(true),
        }),
        false,
        now,
        1_570,
    );
    assert_eq!(model.live_detail.as_deref(), Some("Listening..."));

    // Guide mode yields locally unless Live is active; Drive mode relies on YieldForCommands ack.
    model.settings.mode = Mode::Guide;
    model.live = false;
    let ef_click = apply_brain_event(
        &mut model,
        &mut live,
        BrainEvent::Commands(Commands {
            cmds: vec![WireCommand {
                cmd_id: "c1".into(),
                line: "click 100 200".into(),
                seq: None,
                frame_seq: None,
                mode: None,
                target: None,
                element: None,
                image: None,
                ax_only: None,
            }],
            turn: None,
            frame_seq: None,
        }),
        false,
        now,
        1_600,
    );
    assert_eq!(ef_click.yield_for_guide, Some(false));

    // Launching an app alone does not trigger input yield; combining `open` with desktop input yields with has_open=true.
    let ef_open_only = apply_brain_event(
        &mut model,
        &mut live,
        BrainEvent::Commands(Commands {
            cmds: vec![WireCommand {
                cmd_id: "c2".into(),
                line: "open notepad".into(),
                seq: None,
                frame_seq: None,
                mode: None,
                target: None,
                element: None,
                image: None,
                ax_only: None,
            }],
            turn: None,
            frame_seq: None,
        }),
        false,
        now,
        1_650,
    );
    assert_eq!(ef_open_only.yield_for_guide, None);

    let ef_open_and_type = apply_brain_event(
        &mut model,
        &mut live,
        BrainEvent::Commands(Commands {
            cmds: vec![
                WireCommand {
                    cmd_id: "c2a".into(),
                    line: "open notepad".into(),
                    seq: None,
                    frame_seq: None,
                    mode: None,
                    target: None,
                    element: None,
                    image: None,
                    ax_only: None,
                },
                WireCommand {
                    cmd_id: "c2b".into(),
                    line: "type hello".into(),
                    seq: None,
                    frame_seq: None,
                    mode: None,
                    target: None,
                    element: None,
                    image: None,
                    ax_only: None,
                },
            ],
            turn: None,
            frame_seq: None,
        }),
        false,
        now,
        1_660,
    );
    assert_eq!(ef_open_and_type.yield_for_guide, Some(true));

    model.settings.mode = Mode::Drive;
    model.settings.drive_consent = true;
    model.settings.provider = "Gemini".into();
    let ef_drive = apply_brain_event(
        &mut model,
        &mut live,
        BrainEvent::Commands(Commands {
            cmds: vec![WireCommand {
                cmd_id: "c3".into(),
                line: "click 50 50".into(),
                seq: None,
                frame_seq: None,
                mode: None,
                target: None,
                element: None,
                image: None,
                ax_only: None,
            }],
            turn: None,
            frame_seq: None,
        }),
        false,
        now,
        1_700,
    );
    assert_eq!(ef_drive.yield_for_guide, None);

    // Native Live error while live_wanted=true engages hands-free fallback; quiet mic miss is suppressed.
    live.live_wanted = true;
    let ef_live_err = apply_brain_event(
        &mut model,
        &mut live,
        BrainEvent::LiveState(LiveState {
            on: false,
            provider: Some("gemini".into()),
            fps: None,
            audio_rate: None,
            error: Some("bidi 1008".into()),
        }),
        false,
        now,
        1_800,
    );
    assert!(ef_live_err.engage_fallback);
    assert!(live.engage_fallback(&mut model));
    assert!(model.live);
    assert_eq!(model.live_detail.as_deref(), Some(HANDS_FREE_ACTIVE_DETAIL));

    model.answer = None;
    let _ = apply_brain_event(
        &mut model,
        &mut live,
        BrainEvent::Error(ErrorEvent {
            code: "stt".into(),
            message: "No speech heard".into(),
            speech_fallback: None,
        }),
        false,
        now,
        1_900,
    );
    assert!(model.answer.is_none());
    assert!(model.live);

    // Disabling live_wanted and receiving a hard error surfaces friendly fallback message and clears overlay live.
    live.live_wanted = false;
    live.voice_live_fallback = false;
    let err_fx = apply_live_error(&mut model, &live, "1008 bidiGenerateContent not supported");
    assert!(err_fx.clear_overlay_live);
    assert!(!err_fx.engage_fallback);
    assert!(model.answer_is_problem);
    assert!(
        model
            .answer
            .as_deref()
            .unwrap_or("")
            .contains("Live audio streaming is unavailable")
    );
}

#[test]
fn overlay_ui_events_update_model_and_filter_secrets_from_memory() {
    let dir = TempDir::new("overlay");
    let mut model = isolated_model(&dir);
    let mut live = VoiceLiveTracker::default();

    let fx_lbl = apply_overlay_ui_event(
        &mut model,
        &mut live,
        OverlayUiEvent::Label(LabelUpdated {
            label: "Thinking".into(),
            detail: None,
        }),
        100,
    );
    assert!(fx_lbl.dirty);
    assert_eq!(model.buddy_state, BuddyState::Thinking);
    assert_eq!(model.activity_word.as_deref(), Some("Thinking"));

    let fx_say = apply_overlay_ui_event(&mut model, &mut live, OverlayUiEvent::Say("All set.".into()), 120);
    assert!(fx_say.dirty);
    assert_eq!(model.answer.as_deref(), Some("All set."));
    assert!(!model.answer_is_problem);

    let fx_task = apply_overlay_ui_event(
        &mut model,
        &mut live,
        OverlayUiEvent::TaskUpdated(TaskUpdated {
            task_id: json!("t-safe"),
            state: "active".into(),
            title: "Summarize Q4 roadmap".into(),
            notes: None,
            routine: None,
            origin: Some("user".into()),
        }),
        150,
    );
    assert!(fx_task.save_memory);
    assert_eq!(
        model.current.as_ref().map(|c| c.title.as_str()),
        Some("Summarize Q4 roadmap")
    );

    // Secret-containing task titles must never be persisted to memory.json.
    let _ = apply_overlay_ui_event(
        &mut model,
        &mut live,
        OverlayUiEvent::TaskUpdated(TaskUpdated {
            task_id: json!("t-secret"),
            state: "active".into(),
            title: "Enter password sk-1234567890abcdefghijklmnop into form".into(),
            notes: None,
            routine: None,
            origin: Some("user".into()),
        }),
        160,
    );
    model.memory.save().expect("save memory");
    let reloaded_mem = MemoryStore::new(dir.path.join("memory"));
    assert_eq!(reloaded_mem.contents.tasks.len(), 1);
    assert_eq!(reloaded_mem.contents.tasks[0].text, "Summarize Q4 roadmap");

    // LiveTranscript, ConfirmRequest, ConfirmReply, StopRequested, InsertAnswerRequested
    let _ = apply_overlay_ui_event(
        &mut model,
        &mut live,
        OverlayUiEvent::ConfirmRequest(ConfirmRequest {
            confirm_id: "cf-1".into(),
            cmd_id: None,
            summary: "Click submit".into(),
            countdown_s: 2.3,
        }),
        170,
    );
    assert_eq!(model.countdown, 3);
    let _ = apply_overlay_ui_event(
        &mut model,
        &mut live,
        OverlayUiEvent::ConfirmReply(ConfirmReply {
            confirm_id: "cf-1".into(),
            approved: true,
        }),
        175,
    );
    let _ = apply_overlay_ui_event(
        &mut model,
        &mut live,
        OverlayUiEvent::LiveTranscript(LiveTranscript {
            role: Speaker::User,
            text: "Open notes".into(),
            is_final: Some(true),
        }),
        180,
    );
    assert_eq!(model.live_detail.as_deref(), Some("Open notes"));
    let _ = apply_overlay_ui_event(
        &mut model,
        &mut live,
        OverlayUiEvent::ClockReport(ClockReport {
            cmd_id: "step-1".into(),
            obs: Some(12.0),
            ..Default::default()
        }),
        185,
    );
    let stop_fx = apply_overlay_ui_event(&mut model, &mut live, OverlayUiEvent::StopRequested, 190);
    assert!(stop_fx.stop_task);
    let ins_fx = apply_overlay_ui_event(
        &mut model,
        &mut live,
        OverlayUiEvent::InsertAnswerRequested("paste me".into()),
        195,
    );
    assert_eq!(ins_fx.insert_answer.as_deref(), Some("paste me"));
}

#[test]
fn hands_free_voice_live_vad_completes_utterance_and_honors_cooldown() {
    let dir = TempDir::new("vad");
    let mut model = isolated_model(&dir);
    let mut tracker = VoiceLiveTracker {
        live_wanted: true,
        ..Default::default()
    };
    let t0 = Instant::now();

    // Disconnected -> fallback sets UI state when engaged, while VAD stays dormant.
    assert!(tracker.engage_fallback(&mut model));
    assert!(!tracker.step_vad(&mut model, false, t0, || 0.0).begin_talk);

    model.status = ConnectionStatus::Connected;
    assert!(tracker.engage_fallback(&mut model));

    // TTS currently speaking -> suppresses capture and schedules 250ms post-speech cooldown.
    let while_tts = tracker.step_vad(&mut model, true, t0, || 0.09);
    assert!(!while_tts.begin_talk);
    let just_stopped_tts = tracker.step_vad(&mut model, false, t0 + Duration::from_millis(50), || 0.0);
    assert!(!just_stopped_tts.begin_talk);

    // Still inside 250ms cooldown -> does not begin capture.
    let in_cooldown = tracker.step_vad(&mut model, false, t0 + Duration::from_millis(200), || 0.0);
    assert!(!in_cooldown.begin_talk);

    // Past cooldown -> starts listening and emits BeginTalk.
    let t_start = t0 + Duration::from_millis(320);
    let started = tracker.step_vad(&mut model, false, t_start, || 0.0);
    assert!(started.begin_talk);
    assert!(started.dirty);
    assert!(model.listening);
    assert!(tracker.voice_live_recording);

    // Two consecutive loud frames above noise floor trigger heard_speech = true.
    let _ = tracker.step_vad(&mut model, false, t_start + Duration::from_millis(40), || 0.12);
    assert!(!tracker.voice_live_heard_speech);
    let t_speech = t_start + Duration::from_millis(80);
    let _ = tracker.step_vad(&mut model, false, t_speech, || 0.12);
    assert!(tracker.voice_live_heard_speech);
    assert_eq!(model.live_detail.as_deref(), Some("Listening (hearing speech)..."));

    // Silence < 240ms keeps recording.
    let mid_silence = tracker.step_vad(&mut model, false, t_speech + Duration::from_millis(120), || 0.002);
    assert!(!mid_silence.end_talk);

    // Silence >= 240ms closes utterance with EndTalk and 60ms cooldown.
    let t_done = t_speech + Duration::from_millis(260);
    let ended = tracker.step_vad(&mut model, false, t_done, || 0.002);
    assert!(ended.end_talk);
    assert!(!model.listening);
    assert_eq!(model.live_detail.as_deref(), Some("Thinking..."));
    assert!(
        !tracker
            .step_vad(&mut model, false, t_done + Duration::from_millis(30), || 0.0)
            .begin_talk
    );
    assert!(
        tracker
            .step_vad(&mut model, false, t_done + Duration::from_millis(80), || 0.0)
            .begin_talk
    );

    tracker.stop_all();
    assert!(!tracker.live_wanted);
    assert!(!tracker.voice_live_fallback);
}

#[test]
fn thinking_placeholder_clears_on_listening_and_error() {
    let dir = TempDir::new("thinking-clear");
    let mut model = isolated_model(&dir);
    let mut tracker = VoiceLiveTracker::default();
    let now = Instant::now();

    // Native Live user transcript appends Thinking..., cleared when Label("Listening") returns.
    apply_brain_event(
        &mut model,
        &mut tracker,
        BrainEvent::LiveTranscript(LiveTranscript {
            role: Speaker::User,
            text: "open brave browser".into(),
            is_final: Some(true),
        }),
        false,
        now,
        10,
    );
    assert_eq!(
        model.answer.as_deref(),
        Some("You: \"open brave browser\"\n\nThinking...")
    );
    apply_brain_event(
        &mut model,
        &mut tracker,
        BrainEvent::Label(LabelUpdated {
            label: "Listening".into(),
            detail: None,
        }),
        false,
        now,
        20,
    );
    assert_eq!(model.answer.as_deref(), Some("You: \"open brave browser\""));

    // Fallback VAD Thinking... live_detail clears on BrainEvent::Error.
    tracker.live_wanted = true;
    tracker.voice_live_fallback = true;
    model.live_detail = Some("Thinking...".into());
    apply_brain_event(
        &mut model,
        &mut tracker,
        BrainEvent::Error(ErrorEvent {
            code: "model".into(),
            message: "quota exceeded".into(),
            speech_fallback: None,
        }),
        false,
        now,
        30,
    );
    assert_eq!(model.live_detail.as_deref(), Some(HANDS_FREE_ACTIVE_DETAIL));
    assert_eq!(model.answer.as_deref(), Some("quota exceeded"));
}

#[test]
fn updater_state_transitions_and_unverified_stage_cleanup() {
    let dir = TempDir::new("updater");
    let mut model = isolated_model(&dir);
    model.update.checking = true;

    apply_update_checked(
        &mut model,
        CheckStatus::Available {
            version: "0.4.0".into(),
            tag: "v0.4.0".into(),
            asset_name: "Voxis-0.4.0-x64.msi".into(),
            sha256: "abc".into(),
            size: 1024,
            publisher: Some("Voxis Publisher".into()),
            notes_url: "https://github.com/example/releases/v0.4.0".into(),
        },
    );
    assert!(!model.update.checking);
    assert_eq!(model.update.latest_version.as_deref(), Some("0.4.0"));
    assert_eq!(model.update.menu_title, "Update to 0.4.0...");

    // Unsigned staged payload with publisher: None must fail Authenticode and delete file.
    let fake_msi = dir.path.join("Voxis-0.4.0-x64.msi");
    let bytes = b"unsigned msi bytes";
    std::fs::write(&fake_msi, bytes).expect("write fake msi");
    let asset = DownloadedAsset {
        version: "0.4.0".into(),
        path: fake_msi.clone(),
        sha256: sha256_hex(bytes),
        size: bytes.len() as u64,
        publisher: None,
    };
    let verify_err = verify_staged_download(&asset).unwrap_err();
    assert!(verify_err.contains("Authenticode"), "{verify_err}");
    assert!(!fake_msi.exists(), "failed staged installer must be deleted");

    apply_update_staged(&mut model, Err(verify_err.clone()));
    assert!(model.update.staged_path.is_none());
    assert!(
        model
            .update
            .banner_note
            .as_deref()
            .unwrap_or("")
            .starts_with("Update refused:")
    );

    apply_update_checked(&mut model, CheckStatus::UpToDate);
    assert!(model.update.latest_version.is_none());
    assert!(model.update.status_line.contains("up to date"));
}

#[test]
fn key_check_and_model_probe_transitions_update_provider_and_best_model() {
    let dir = TempDir::new("keys");
    let mut model = isolated_model(&dir);
    model.settings.provider = "Demo".into();
    model.settings.model = "demo".into();
    model.onboarding_open = false;
    model.status = ConnectionStatus::Connected;
    model.probing_models = true;

    let kfx = apply_key_checked(&mut model, "GEMINI_API_KEY", KeyVerdict::Valid, true);
    assert!(kfx.save_settings);
    assert!(kfx.reconnect_brain);
    assert_eq!(kfx.probe_provider.as_deref(), Some("Gemini"));
    assert_eq!(model.onboarding_key_check, KeyCheckPhase::Done(KeyVerdict::Valid));
    assert_eq!(model.settings_key_check, KeyCheckPhase::Done(KeyVerdict::Valid));
    assert!(model.saved_keys.contains("GEMINI_API_KEY"));
    assert_eq!(model.settings.provider, "Gemini");

    let mfx = apply_models_detected(
        &mut model,
        "Gemini",
        Ok(ModelProbeResult {
            best_model: "gemini-3-flash-preview".into(),
            available_models: vec!["gemini-3-flash-preview".into(), "gemini-2.5-pro".into()],
            note: "Verified 2 models".into(),
        }),
    );
    assert!(!model.probing_models);
    assert!(mfx.save_settings);
    assert!(mfx.reconnect_brain);
    assert_eq!(model.settings.model, "gemini-3-flash-preview");
    assert_eq!(model.settings_model_field.text, "gemini-3-flash-preview");
    assert_eq!(model.model_probe_note.as_deref(), Some("Verified 2 models"));

    let _ = apply_models_detected(&mut model, "Gemini", Err("timeout".into()));
    assert_eq!(
        model.model_probe_note.as_deref(),
        Some("Model auto-detect failed: timeout")
    );
}

#[test]
fn d2d_offscreen_surfaces_render_and_dispatch_ui_events() {
    win::init().expect("COM and DPI initialization");
    let engine = D2DEngine::new().expect("Direct2D/DWrite/WIC initialization");
    let dir = TempDir::new("render");
    let mut model = isolated_model(&dir);
    model.onboarding.step = OnboardingStep::Agent;

    for pal in [Palette::dark(), Palette::light()] {
        let cb = render_command_box_surface(&engine, &model, &pal, 1.0).expect("render command box");
        assert!(cb.width_px > 0 && cb.height_px > 0);
        let st = render_settings_surface(&engine, &model, &pal, 1.0).expect("render settings");
        assert!(st.width_px > 0 && st.height_px > 0);
        let ob = render_onboarding_surface(&engine, &model, &pal, 1.0).expect("render onboarding");
        assert!(ob.width_px > 0 && ob.height_px > 0);
        let disc = render_offscreen(&engine, DISCLOSURE_WIDTH, DISCLOSURE_HEIGHT, 1.0, |p| {
            let mut hits = HitMap::default();
            paint_disclosure_dialog(p, &pal, &mut hits, &model, DISCLOSURE_WIDTH, DISCLOSURE_HEIGHT);
        })
        .expect("render disclosure");
        assert!(disc.width_px > 0 && disc.height_px > 0);
    }

    // Dispatch focus, typing, submit, and settings navigation events via CommandBox & Settings views.
    assert!(handle_command_box_event(
        &mut model,
        &ViewEvent::Click {
            id: "field_ask",
            arg: String::new(),
            x_dip: 50.0,
            y_dip: 50.0,
        },
    ));
    assert_eq!(model.active_field, ActiveField::CommandAsk);
    for ch in ['h', 'i'] {
        assert!(handle_command_box_event(&mut model, &ViewEvent::Char { ch }));
    }
    assert!(handle_command_box_event(
        &mut model,
        &ViewEvent::Click {
            id: "cb_submit_ask",
            arg: String::new(),
            x_dip: 100.0,
            y_dip: 50.0,
        },
    ));
    assert_eq!(
        model.commands.pop(),
        Some(UiCommand::Ask {
            text: "hi".into(),
            replay: false
        })
    );

    assert!(handle_command_box_event(
        &mut model,
        &ViewEvent::Click {
            id: "cb_open_models",
            arg: String::new(),
            x_dip: 10.0,
            y_dip: 10.0,
        },
    ));
    assert_eq!(
        model.commands.pop(),
        Some(UiCommand::OpenSettings(Some(SettingsTab::Models)))
    );

    model.settings_open = true;
    assert!(handle_settings_event(&mut model, &ViewEvent::Closed));
    assert!(!model.settings_open);
    assert_eq!(model.commands.pop(), Some(UiCommand::SaveSettings));
}
