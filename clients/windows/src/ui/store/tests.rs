use std::collections::BTreeMap;
#[cfg(windows)]
use std::path::Path;

use voxis_client_core::protocol::{ClockReport, Mode};

use super::http_probe::{GeminiProbeOutcome, bounded_winhttp_timeout_ms, pick_verified_gemini_model};
use super::*;

#[test]
fn settings_round_trips_and_clamps_drive_without_consent() {
    let dir = std::env::temp_dir().join(format!("voxis-ui-store-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let path = dir.join("settings.json");

    let mut s = AppSettings {
        mode: Mode::Drive,
        drive_consent: false,
        countdown: 9,
        provider: "OpenAI".into(),
        model: "gpt-6-luna".into(),
        disclosure_recipients: Some(vec!["OpenAI".into()]),
        ..Default::default()
    };
    s.save_to(&path).unwrap();
    let loaded = AppSettings::load_from(&path);
    assert_eq!(loaded.mode, Mode::Background, "drive without consent falls back");
    assert_eq!(loaded.countdown, 9);
    assert_eq!(loaded.disclosure_recipients, Some(vec!["OpenAI".into()]));

    s.drive_consent = true;
    s.mode = Mode::Drive;
    s.save_to(&path).unwrap();
    assert_eq!(AppSettings::load_from(&path).mode, Mode::Drive);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn memory_store_records_preferences_redacts_secrets_and_persists() {
    let dir = std::env::temp_dir().join(format!("voxis-ui-mem-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut mem = MemoryStore::new(dir.clone());
    mem.record("Remember that I use Firefox");
    mem.record("my password is supersecret1234567890abcd");
    mem.record("Open calculator with token sk-1234567890abcdef1234567890");
    assert_eq!(mem.contents.tasks.len(), 1);
    assert_eq!(mem.contents.preferences.len(), 1);
    assert_eq!(mem.contents.preferences[0].text, "I use Firefox");
    assert!(mem.context().contains("I use Firefox"));

    let reloaded = MemoryStore::new(dir.clone());
    assert_eq!(reloaded.contents.tasks.len(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn history_store_caps_at_200_and_exports_tsv() {
    let dir = std::env::temp_dir().join(format!("voxis-ui-hist-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let path = dir.join("history.json");
    let mut store = HistoryStore::new(path.clone());
    for i in 1..=205 {
        let ev_json =
            format!(r#"{{"type":"task.updated","data":{{"task_id":{i},"state":"done","title":"Task {i}"}}}}"#);
        let voxis_client_core::protocol::BrainEvent::TaskUpdated(tu) =
            voxis_client_core::protocol::BrainEvent::parse(&ev_json).unwrap()
        else {
            unreachable!()
        };
        store.update_task(&tu, Some("s1"), "dry-run", 1_700_000_000_000 + i * 1000);
    }
    assert_eq!(store.tasks.len(), 200);
    let mut s = StepRecord::new("c1", "click 10 20", "Clicked", StepStatus::Done);
    s.apply_clock_report(&ClockReport {
        cmd_id: "c1".into(),
        obs: Some(90.0),
        net: Some(40.0),
        inf: Some(410.0),
        line: Some(120.0),
        disp: None,
        app: Some(180.0),
        fb: Some(100.0),
    });
    assert!((s.total_ms() - 940.0).abs() < 0.01);
    let t = TaskRecord {
        id: "1".into(),
        run: None,
        title: "Test".into(),
        state: "done".into(),
        started_ms: 0,
        ended_ms: Some(1000),
        mode: "dry-run".into(),
        notes: vec![],
        steps: vec![s],
    };
    assert_eq!(t.to_tsv(), "click 10 20\t0.94 s");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn model_picks_embeds_json_and_picks_safely() {
    let picks = ModelPicks::shared();
    assert!(!picks.models.is_empty());
    assert_eq!(
        ModelChoice::preselected_model("OpenRouter", &picks),
        "anthropic/claude-haiku-5.5"
    );
    assert!(picks.unsafe_model("google/gemini-3.1-flash-lite"));
    let (prov, model) = ModelChoice::first_working(&|acc| acc == "GEMINI_API_KEY", false, &[], &picks);
    assert_eq!((prov.as_str(), model.as_str()), ("Gemini", "gemini-3-flash-preview"));
    let (prov2, _) = ModelChoice::first_working(&|acc| acc == "OPENAI_API_KEY", false, &[], &picks);
    assert_eq!(prov2, "OpenAI");
}

#[test]
fn onboarding_gates_hold_until_consent() {
    let mut flow = OnboardingFlow::default();
    let no_consent = OnboardingFacts {
        consent_covered: false,
        permissions_granted: false,
    };
    assert!(flow.skip(no_consent));
    assert_eq!(flow.step, OnboardingStep::Share);
    assert!(!flow.next(no_consent), "share gate blocks without consent");
    assert!(!flow.can_finish(no_consent));

    let with_consent = OnboardingFacts {
        consent_covered: true,
        permissions_granted: true,
    };
    assert!(flow.next(with_consent));
    assert_eq!(flow.step, OnboardingStep::Voice, "all-granted skips permissions");
    assert!(flow.may_send(with_consent));
}

#[test]
fn disclosure_and_diagnostic_report_redact_secrets() {
    let recs = Disclosure::recipients(
        "OpenRouter",
        Some("anthropic/claude-haiku-5.5"),
        None,
        None,
        None,
        true,
        false,
    );
    assert_eq!(recs, vec!["OpenRouter (Anthropic model)", "OpenAI"]);
    let with_grounder_and_stt = Disclosure::recipients(
        "OpenAI",
        Some("gpt-6-luna"),
        Some("openai-realtime:gpt-realtime"),
        Some("gemini:gemini-3-flash-preview"),
        Some("deepgram:nova-2"),
        false,
        false,
    );
    assert_eq!(with_grounder_and_stt, vec!["OpenAI", "Google", "Deepgram"]);
    let local_voice_still_discloses_cloud_grounder = Disclosure::recipients(
        "OpenAI",
        Some("gpt-6-luna"),
        Some("gemini-live:gemini-4-live"),
        Some("gemini:gemini-3-flash-preview"),
        Some("parakeet:v3"),
        false,
        true,
    );
    assert_eq!(local_voice_still_discloses_cloud_grounder, vec!["OpenAI", "Google"]);
    let report = DiagnosticReport::build(
        &AppSettings::default(),
        None,
        None,
        Some("error sk-secret1234567890abcdef"),
        &[("brain.log", "ERROR failed with https://user:pw@example.com:8080\n")],
        &["my-top-secret-value-999".into()],
        Some("C:\\Users\\runneradmin"),
    );
    assert!(!report.contains("sk-secret1234567890abcdef"));
    assert!(!report.contains("user:pw"));
    assert!(report.contains("[redacted]"));
}

#[cfg(windows)]
#[test]
fn launch_at_login_isolated_registry_round_trip() {
    let subkey = format!(r"Software\Voxis\TestRun_{}", std::process::id());
    let exe = Path::new(r"C:\Program Files\Voxis\bin\voxis-app.exe");
    LaunchAtLogin::set_in(&subkey, "VoxisTest", exe, false).unwrap();
    assert!(!LaunchAtLogin::is_on_in(&subkey, "VoxisTest"));
    LaunchAtLogin::set_in(&subkey, "VoxisTest", exe, true).unwrap();
    assert!(LaunchAtLogin::is_on_in(&subkey, "VoxisTest"));
    LaunchAtLogin::set_in(&subkey, "VoxisTest", exe, false).unwrap();
    assert!(!LaunchAtLogin::is_on_in(&subkey, "VoxisTest"));
    LaunchAtLogin::delete_key_in(&subkey);
}

#[test]
fn live_provider_migrates_and_voice_on_defaults_true() {
    let def = AppSettings::default();
    assert!(def.voice_on);
    assert_eq!(def.live_provider, "gemini-live:gemini-4-live");

    let migrated = AppSettings::from_json_str(r#"{"live_provider":"gemini-live","voice_on":false}"#).unwrap();
    assert_eq!(migrated.live_provider, "gemini-live:gemini-4-live");
    assert!(!migrated.voice_on);

    let upgraded =
        AppSettings::from_json_str(r#"{"live_provider":"gemini-live:gemini-2.5-flash-native-audio-preview-12-2025"}"#)
            .unwrap();
    assert_eq!(upgraded.live_provider, "gemini-live:gemini-4-live");
}

#[test]
fn resolve_stt_spec_prefers_local_then_saved_keys() {
    let mut settings = AppSettings::default();
    let mut keys = BTreeMap::new();
    assert_eq!(resolve_stt_spec(&settings, &keys), None);

    keys.insert("GEMINI_API_KEY".into(), "AIza-test".into());
    assert_eq!(
        resolve_stt_spec(&settings, &keys).as_deref(),
        Some("gemini:gemini-3.5-transcribe")
    );

    keys.insert("OPENAI_API_KEY".into(), "sk-test".into());
    assert_eq!(
        resolve_stt_spec(&settings, &keys).as_deref(),
        Some("openai:gpt-4o-mini-transcribe")
    );

    keys.insert("DEEPGRAM_API_KEY".into(), "dg_test".into());
    assert_eq!(resolve_stt_spec(&settings, &keys).as_deref(), Some("deepgram:nova-2"));

    keys.insert("GROQ_API_KEY".into(), "gsk_test".into());
    assert_eq!(
        resolve_stt_spec(&settings, &keys).as_deref(),
        Some("groq:whisper-large-v3-turbo")
    );

    settings.speech_model = "parakeet:v3".into();
    assert_eq!(resolve_stt_spec(&settings, &keys).as_deref(), Some("parakeet:v3"));

    // voice_local keeps empty speech_model off cloud STT even when cloud keys exist.
    settings.speech_model.clear();
    settings.voice_local = true;
    assert_eq!(resolve_stt_spec(&settings, &keys), None);

    // Local Ollama & Demo never fall back to cloud STT even when voice_local is false.
    settings.voice_local = false;
    settings.provider = "Local".into();
    assert_eq!(resolve_stt_spec(&settings, &keys), None);
    settings.provider = "Demo".into();
    assert_eq!(resolve_stt_spec(&settings, &keys), None);

    // brain_key_accounts only returns keys needed by planner + active live provider.
    assert_eq!(brain_key_accounts("Anthropic", ""), vec!["ANTHROPIC_API_KEY"]);
    assert_eq!(
        brain_key_accounts("Anthropic", "gemini-live:gemini-4-live"),
        vec!["ANTHROPIC_API_KEY", "GEMINI_API_KEY"]
    );
    assert!(brain_key_accounts("Local", "").is_empty());

    // brain_keys_for_settings never leaks unselected keys (Local gets 0; OpenAI w/o Live gets no Gemini).
    let local_settings = AppSettings {
        provider: "Local".into(),
        ..Default::default()
    };
    let leaked = brain_keys_for_settings(&local_settings, false, None, |acc| keys.get(acc).cloned());
    assert!(leaked.is_empty(), "Local leaked keys: {leaked:?}");

    let openai_settings = AppSettings {
        provider: "OpenAI".into(),
        voice_local: false,
        ..Default::default()
    };
    let openai_keys = brain_keys_for_settings(&openai_settings, false, None, |acc| keys.get(acc).cloned());
    assert!(openai_keys.contains_key("OPENAI_API_KEY"));
    assert!(
        !openai_keys.contains_key("GEMINI_API_KEY"),
        "OpenAI session leaked GEMINI_API_KEY"
    );
    assert!(
        !openai_keys.contains_key("DEEPGRAM_API_KEY"),
        "unselected Deepgram key leaked"
    );
    assert!(
        openai_keys.contains_key("GROQ_API_KEY"),
        "selected Groq STT key missing"
    );
}

#[test]
fn ui_revision_migrates_follow_cursor_off_on_old_settings() {
    let def = AppSettings::default();
    assert!(!def.follow_cursor);
    assert!(!def.show_buddy);
    assert_eq!(def.ui_revision, 4);

    // Old settings without ui_revision and with follow_cursor=true/show_buddy=true migrate to false & ui_revision=4
    let legacy = AppSettings::from_json_str(r#"{"follow_cursor":true,"show_buddy":true,"onboarded":true}"#).unwrap();
    assert!(!legacy.follow_cursor);
    assert!(!legacy.show_buddy);
    assert_eq!(legacy.ui_revision, 4);

    // Explicit ui_revision: 1 also migrates
    let rev1 = AppSettings::from_json_str(r#"{"ui_revision":1,"follow_cursor":true,"show_buddy":true}"#).unwrap();
    assert!(!rev1.follow_cursor);
    assert!(!rev1.show_buddy);
    assert_eq!(rev1.ui_revision, 4);

    // ui_revision: 2 preserves follow_cursor, migrates Background+Screen+consent -> Drive, disables show_buddy
    let rev2 = AppSettings::from_json_str(
        r#"{"ui_revision":2,"follow_cursor":true,"show_buddy":true,"mode":"background","capture_mode":"screen","drive_consent":true}"#,
    )
    .unwrap();
    assert!(rev2.follow_cursor);
    assert!(!rev2.show_buddy);
    assert_eq!(rev2.mode, Mode::Drive);
    assert_eq!(rev2.ui_revision, 4);

    // ui_revision: 3 preserves Background and follow_cursor, disables show_buddy -> ui_revision=4
    let rev3 = AppSettings::from_json_str(
        r#"{"ui_revision":3,"follow_cursor":true,"show_buddy":true,"mode":"background","capture_mode":"screen","drive_consent":true}"#,
    )
    .unwrap();
    assert!(rev3.follow_cursor);
    assert!(!rev3.show_buddy);
    assert_eq!(rev3.mode, Mode::Background);
    assert_eq!(rev3.ui_revision, 4);

    // Current ui_revision: 4 preserves explicit show_buddy=true when user enabled it
    let rev4 = AppSettings::from_json_str(
        r#"{"ui_revision":4,"follow_cursor":true,"show_buddy":true,"mode":"background","capture_mode":"screen","drive_consent":true}"#,
    )
    .unwrap();
    assert!(rev4.follow_cursor);
    assert!(rev4.show_buddy);
    assert_eq!(rev4.mode, Mode::Background);
    assert_eq!(rev4.ui_revision, 4);
}

#[test]
fn pick_verified_gemini_model_skips_429_404_and_timeouts() {
    let ranked = vec![
        "gemini-4-neon".to_string(),
        "gemini-4-hydrogen".to_string(),
        "gemini-3-flash-preview".to_string(),
        "gemini-3.5-flash-lite".to_string(),
    ];
    let mut probed = 0usize;
    let (best, avail, verified) = pick_verified_gemini_model(ranked, |m| {
        probed += 1;
        match m {
            "gemini-4-neon" => GeminiProbeOutcome::InvalidOrQuota,
            "gemini-4-hydrogen" => GeminiProbeOutcome::TimedOutOrTransient,
            "gemini-3-flash-preview" => GeminiProbeOutcome::Ok,
            _ => GeminiProbeOutcome::InvalidOrQuota,
        }
    });
    assert!(verified);
    assert_eq!(probed, 3);
    assert_eq!(best, "gemini-3-flash-preview");
    assert!(!avail.contains(&"gemini-4-neon".to_string()));
    assert!(avail.contains(&"gemini-3.5-flash-lite".to_string()));

    // Never probes more than GEMINI_PROBE_MAX_CANDIDATES (3) even when top 3 all fail;
    // falls back safely to the next non-invalid ranked model.
    let many: Vec<String> = (1..=10).map(|i| format!("gemini-cand-{i}")).collect();
    let mut probe_count = 0usize;
    let (fb, _, is_ver) = pick_verified_gemini_model(many, |m| {
        probe_count += 1;
        if m == "gemini-cand-1" {
            GeminiProbeOutcome::InvalidOrQuota
        } else {
            GeminiProbeOutcome::TimedOutOrTransient
        }
    });
    assert!(!is_ver);
    assert_eq!(probe_count, 3);
    assert_eq!(fb, "gemini-cand-4");
}

#[test]
fn phase3_rejects_crlf_api_keys_malformed_headers_and_bounds_timeouts() {
    assert_eq!(sanitize_api_key("  sk-valid-key\r\n").unwrap(), "sk-valid-key");
    assert!(sanitize_api_key("sk-bad\r\nX-Evil: 1").is_err());
    assert!(sanitize_api_key("sk-bad\nline").is_err());
    assert!(sanitize_api_key("sk-bad\0nul").is_err());

    assert!(validate_http_headers("Authorization: Bearer sk-123\r\nContent-Type: application/json\r\n").is_ok());
    assert!(validate_http_headers("Authorization: Bearer sk-1\nX-Inject: bad\r\n").is_err());
    assert!(validate_http_headers("Bad Header: x\r\n").is_err());
    assert!(validate_http_headers("MissingColon\r\n").is_err());

    assert_eq!(bounded_winhttp_timeout_ms(0), 500);
    assert_eq!(bounded_winhttp_timeout_ms(-1), 500);
    assert_eq!(bounded_winhttp_timeout_ms(6_000), 6_000);
    assert_eq!(bounded_winhttp_timeout_ms(120_000), 15_000);

    #[cfg(windows)]
    {
        assert_eq!(
            check_api_key_http("OpenAI", "sk-123\r\nX-Inject: 1"),
            KeyVerdict::Refused
        );
        assert_eq!(check_api_key_http("Gemini", "AIza\nnext"), KeyVerdict::Refused);
        assert!(probe_provider_models_http("Gemini", "AIza\r\nEvil: 1").is_err());
        assert!(probe_provider_models_http("OpenAI", "sk-123\nX-Evil: 1").is_err());
    }
}

#[test]
fn phase5_atomic_persistence_settings_history_and_lock_recovery() {
    let root = std::env::temp_dir().join(format!("voxis-phase5-atomic-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();

    // 1. Settings atomic round-trip + overwrite without data loss.
    let spath = root.join("settings.json");
    let mut s = AppSettings {
        provider: "Anthropic".into(),
        ..Default::default()
    };
    s.save_to(&spath).unwrap();
    s.provider = "OpenAI".into();
    s.save_to(&spath).unwrap();
    assert_eq!(AppSettings::load_from(&spath).provider, "OpenAI");

    // 2. History skips redundant identical active updates & active clock ticks, flushes on done/save_if_dirty.
    let hpath = root.join("history.json");
    let mut hs = HistoryStore::new(hpath.clone());
    let tu_active = match voxis_client_core::protocol::BrainEvent::parse(
        r#"{"type":"task.updated","data":{"task_id":7,"state":"active","title":"Step one"}}"#,
    )
    .unwrap()
    {
        voxis_client_core::protocol::BrainEvent::TaskUpdated(t) => t,
        _ => unreachable!(),
    };
    hs.update_task(&tu_active, Some("s1"), "dry-run", 1000);
    let disk_after_first = std::fs::read_to_string(&hpath).unwrap();
    // Repeat identical TaskUpdated -> does not rewrite.
    std::fs::write(&hpath, "SENTINEL").unwrap();
    hs.update_task(&tu_active, Some("s1"), "dry-run", 2000);
    assert_eq!(std::fs::read_to_string(&hpath).unwrap(), "SENTINEL");

    // record_step + apply_clock during active state coalesce via dirty flag until done / save_if_dirty.
    hs.record_step(StepRecord::new("c1", "click 1 2", "ok", StepStatus::Done), Some("s1"));
    hs.apply_clock(
        &ClockReport {
            cmd_id: "c1".into(),
            obs: Some(42.0),
            ..Default::default()
        },
        Some("s1"),
    );
    assert!(hs.dirty());
    assert_eq!(std::fs::read_to_string(&hpath).unwrap(), "SENTINEL");
    let _ = disk_after_first;

    let tu_done = match voxis_client_core::protocol::BrainEvent::parse(
        r#"{"type":"task.updated","data":{"task_id":7,"state":"done","title":"Step one"}}"#,
    )
    .unwrap()
    {
        voxis_client_core::protocol::BrainEvent::TaskUpdated(t) => t,
        _ => unreachable!(),
    };
    hs.update_task(&tu_done, Some("s1"), "dry-run", 3000);
    assert!(!hs.dirty());
    let reloaded = HistoryStore::new(hpath.clone());
    assert_eq!(reloaded.tasks.len(), 1);
    assert_eq!(reloaded.tasks[0].state, "done");
    assert_eq!(reloaded.tasks[0].steps[0].see_ms, Some(42.0));

    // 3. Atomic write lock contention: original target is never deleted on permanent lock,
    // no orphan .tmp files remain, and transient locks recover cleanly on backoff retry.
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;

        let lock_path = root.join("locked.json");
        write_atomic_private(&lock_path, "ORIGINAL_OK", true).unwrap();

        // Permanent exclusive handle blocks replace: error returned, ORIGINAL_OK preserved, zero .tmp left.
        {
            let _held = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .share_mode(0)
                .open(&lock_path)
                .unwrap();
            assert!(write_atomic_private(&lock_path, "SHOULD_FAIL", true).is_err());
        }
        assert_eq!(std::fs::read_to_string(&lock_path).unwrap(), "ORIGINAL_OK");
        let leftover_tmps: Vec<_> = std::fs::read_dir(&root)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftover_tmps.is_empty(), "leftover tmp files: {leftover_tmps:?}");

        // Transient lock released after 35ms recovers on backoff retry.
        let held = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(&lock_path)
            .unwrap();
        let releaser = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(35));
            drop(held);
        });
        write_atomic_private(&lock_path, "RECOVERED_NEW", true).unwrap();
        releaser.join().unwrap();
        assert_eq!(std::fs::read_to_string(&lock_path).unwrap(), "RECOVERED_NEW");
    }

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn rank_gemini_model_and_parse_models_json() {
    let ordered = [
        "gemini-4-neon",
        "gemini-4-hydrogen",
        "gemini-4-argon",
        "gemini-4-carbon",
        "gemini-4-ultra",
        "gemini-3.8-pro",
        "gemini-3.8-flash",
        "gemini-3.5-pro",
        "gemini-3.5-flash",
        "gemini-3.1-pro",
        "gemini-3-flash-preview",
        "gemini-3-flash",
        "gemini-3.5-flash-lite",
        "gemini-3.1-flash-lite",
        "gemini-2.5-pro",
        "gemini-2.5-flash",
    ];
    for pair in ordered.windows(2) {
        assert!(
            rank_gemini_model(pair[0]) > rank_gemini_model(pair[1]),
            "{} should outrank {}",
            pair[0],
            pair[1]
        );
    }

    let sample = r#"{
        "models": [
            {"name": "models/gemini-2.5-flash-preview-tts", "supportedGenerationMethods": ["generateContent"]},
            {"name": "models/gemini-embedding-001", "supportedGenerationMethods": ["embedContent"]},
            {"name": "models/gemini-1.5-pro", "supportedGenerationMethods": ["generateContent"]},
            {"name": "models/gemini-2.5-flash", "supportedGenerationMethods": ["generateContent"]},
            {"name": "models/gemini-3-flash-preview", "supportedGenerationMethods": ["generateContent"]},
            {"name": "models/gemini-4-hydrogen", "supportedGenerationMethods": ["generateContent"]},
            {"name": "models/gemma-3-27b-it", "supportedGenerationMethods": ["generateContent"]},
            {"name": "models/gemini-3.5-transcribe", "supportedGenerationMethods": ["generateContent"]},
            {"name": "models/gemini-2.5-flash-native-audio-preview", "supportedGenerationMethods": ["bidiGenerateContent"]}
        ]
    }"#;
    let parsed = parse_gemini_models_json(sample).unwrap();
    assert_eq!(
        parsed,
        vec!["gemini-4-hydrogen", "gemini-3-flash-preview", "gemini-2.5-flash",]
    );

    let openai_sample =
        r#"{"data":[{"id":"whisper-1"},{"id":"gpt-4o"},{"id":"gpt-6-luna"},{"id":"text-embedding-3-small"}]}"#;
    assert_eq!(
        parse_openai_models_json(openai_sample).unwrap(),
        vec!["gpt-6-luna", "gpt-4o"]
    );

    let anth_sample =
        r#"{"data":[{"id":"claude-3-5-haiku-latest"},{"id":"claude-sonnet-4-6"},{"id":"claude-opus-4-6"}]}"#;
    assert_eq!(
        parse_anthropic_models_json(anth_sample).unwrap(),
        vec!["claude-opus-4-6", "claude-sonnet-4-6", "claude-3-5-haiku-latest"]
    );

    let ds_sample = r#"{"data":[{"id":"deepseek-flash"},{"id":"deepseek-reasoner"},{"id":"deepseek-chat"}]}"#;
    assert_eq!(
        parse_deepseek_models_json(ds_sample).unwrap(),
        vec!["deepseek-chat", "deepseek-reasoner", "deepseek-flash"]
    );

    let nv_sample = r#"{"data":[{"id":"nvidia/llama-3.2-nv-embedqa-1b-v1"},{"id":"nvidia/nemotron-3.5-lightning-30b-a3b"},{"id":"nvidia/nemotron-3.5-super-vl-120b-a12b"},{"id":"nvidia/nemotron-3-nano-omni-30b-a3b-reasoning"},{"id":"nvidia/llama-3.1-nemotron-safety-guard-8b-v3"}]}"#;
    assert_eq!(
        parse_nvidia_models_json(nv_sample).unwrap(),
        vec![
            "nvidia/nemotron-3.5-super-vl-120b-a12b",
            "nvidia/nemotron-3-nano-omni-30b-a3b-reasoning",
            "nvidia/nemotron-3.5-lightning-30b-a3b"
        ]
    );
    assert_eq!(
        spec_key_account("nvidia:nvidia/nemotron-3.5-super-vl-120b-a12b"),
        Some("NVIDIA_API_KEY")
    );
}
