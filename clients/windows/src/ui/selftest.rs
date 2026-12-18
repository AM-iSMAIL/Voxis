//! Non-interactive `--self-test <DIR>` and `--shot <NAME> [--out <PATH>] [--theme light|dark]`
//! verification and screenshot harness for Voxis Windows UI & Overlay.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use voxis_client_core::backend::{Backends, OverlayBackend};
use voxis_client_core::fakes::{FakeAccessibility, FakeAudio, FakeCapture, FakeInput, FakeProbe, FakeShell};
use voxis_client_core::lines::{DrawCommand, DrawShape};
use voxis_client_core::owner;
use voxis_client_core::plan::Mapping;
use voxis_client_core::protocol::{BrainEvent, Mode, Say};
use voxis_client_core::safety::{ConfirmPolicy, EVENT_TAG};
use voxis_client_core::session::{Client, ClientConfig};
use voxis_client_core::transport::WsTransport;

use super::app_runtime::{build_brain_command, find_python_exe};
use super::command_box::{COMMAND_BOX_HEIGHT, COMMAND_BOX_WIDTH, render_command_box_surface};
use super::controls::{UiWindow, WindowChrome, render_offscreen};
use super::draw::{ConfirmSource, Point2, Rect2};
use super::history::render_history_surface;
use super::model::{AppModel, SettingsTab, sample_model};
use super::onboarding::{DISCLOSURE_HEIGHT, DISCLOSURE_WIDTH, paint_disclosure_dialog, render_onboarding_surface};
use super::overlay::{
    OverlayHost, OverlayShared, WinOverlayBackend, confirm_pill_size, paint_buddy_surface, paint_confirm_pill,
    paint_draw_board,
};
use super::render::{D2DEngine, HitMap, RenderSurface};
use super::settings::render_settings_surface;
use super::store::{AppSettings, HistoryStore, MemoryStore, OnboardingFlow, OnboardingStep, now_epoch_ms};
use serde_json::{Map, Value, json};

use super::theme::{BuddyState, Palette, ThemeMode};
use super::tray::build_drop_hicon;
use crate::win;

pub fn run_self_test(out_dir: &Path) -> i32 {
    let started = Instant::now();
    let _ = fs::create_dir_all(out_dir);
    let _ = win::init();

    let engine = match D2DEngine::new() {
        Ok(e) => e,
        Err(e) => {
            eprintln!("D2DEngine::new failed: {e}");
            return 2;
        }
    };
    let pal = Palette::light();

    // 1. Verify Store persistence + privacy redaction + Drive clamping in isolated <DIR>
    let store_ok = verify_isolated_stores(out_dir);

    // 2. Verify ConfirmPill safety guards (EVENT_TAG, Return/Space, settle guard, hover-pause, Esc)
    let pill_ok = verify_confirm_pill_guards();

    // 3. Verify Disclosure consent gate holds before accept and opens after accept
    let now_ms = now_epoch_ms();
    let gate_settings = AppSettings {
        provider: "Demo".into(),
        model: "demo".into(),
        ..Default::default()
    };
    let gate_hist = HistoryStore::new(out_dir.join("history.json"));
    let gate_mem = MemoryStore::new(out_dir.join("memory"));
    let mut model = AppModel::new(gate_settings, gate_hist, gate_mem);
    model.now_ms = now_ms;
    model.onboarding = OnboardingFlow::walked_to(OnboardingStep::Share);
    model.saved_keys.clear();

    let gate_held_before = !model.disclosure_accepted() && !model.onboarding.can_continue(model.onboarding_facts());
    let rec = model.recipients();
    model.consent.accept(&rec);
    model.settings.disclosure_recipients = model.consent.stored();
    let gate_open_after = model.disclosure_accepted() && model.onboarding.can_continue(model.onboarding_facts());
    let disclosure_gate_held = gate_held_before && gate_open_after;

    // 4. Verify live Windows UI controls (Tray HICON, OverlayHost, UiWindow) instantiate & clean up safely
    let hicon_ok = build_drop_hicon(&engine, true, false).is_ok_and(|ic| {
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::DestroyIcon(ic);
        }
        true
    });

    let overlay_shared = Arc::new(Mutex::new(OverlayShared::new()));
    let rc_eng = Rc::new(engine);
    let overlay_host_ok = OverlayHost::new(overlay_shared.clone(), rc_eng.clone())
        .map(|mut h| {
            h.step();
            true
        })
        .unwrap_or(false);

    let app_icon_ok = unsafe {
        windows::Win32::System::LibraryLoader::GetModuleHandleW(None)
            .ok()
            .and_then(|hinst| {
                windows::Win32::UI::WindowsAndMessaging::LoadIconW(
                    Some(hinst.into()),
                    windows::core::PCWSTR(std::ptr::without_provenance(1)),
                )
                .ok()
            })
            .is_some_and(|ic| !ic.is_invalid())
    };

    let window_ok = {
        UiWindow::create(
            rc_eng.clone(),
            "Voxis SelfTest",
            360.0,
            240.0,
            WindowChrome::PopupFlyout,
            true,
            Box::new(|p, pal, _hits, w, h, _| {
                p.fill_rect(super::render::FRect::new(0.0, 0.0, w, h), pal.surface);
            }),
            Box::new(|_| false),
        )
        .is_ok()
            && UiWindow::create(
                rc_eng.clone(),
                "Voxis SelfTest MainApp",
                COMMAND_BOX_WIDTH,
                COMMAND_BOX_HEIGHT,
                WindowChrome::MainApp,
                true,
                Box::new(|p, pal, _hits, w, h, _| {
                    p.fill_rect(super::render::FRect::new(0.0, 0.0, w, h), pal.surface);
                }),
                Box::new(|_| false),
            )
            .is_ok_and(|w| !w.is_maximized())
    };

    // 5. Render all 6 PNG screenshots cleanly
    let mut shots_saved = Vec::new();
    let sample = sample_model(now_ms);
    let mut save_shot = |name: &str, res: Result<RenderSurface, String>| -> bool {
        let path = out_dir.join(name);
        match res.and_then(|s| s.save_png(&rc_eng, &path)) {
            Ok(()) => {
                let non_empty = fs::metadata(&path).is_ok_and(|m| m.len() > 100);
                if non_empty {
                    shots_saved.push(name.to_string());
                }
                non_empty
            }
            Err(e) => {
                eprintln!("shot {name} failed: {e}");
                false
            }
        }
    };

    let cb_surf = render_command_box_surface(&rc_eng, &sample, &pal, 1.5);
    let cb_dims_ok = cb_surf.as_ref().is_ok_and(|s| {
        s.width_px == (COMMAND_BOX_WIDTH * 1.5).round() as u32
            && s.height_px == (COMMAND_BOX_HEIGHT * 1.5).round() as u32
    });
    let s1 = cb_dims_ok && save_shot("command_box.png", cb_surf);
    let mut ob_sample = sample.clone_for_shot();
    ob_sample.onboarding = OnboardingFlow::walked_to(OnboardingStep::Agent);
    let s2 = save_shot(
        "onboarding.png",
        render_onboarding_surface(&rc_eng, &ob_sample, &pal, 1.25),
    );
    let s3 = save_shot("settings.png", render_settings_surface(&rc_eng, &sample, &pal, 1.25));
    let s4 = save_shot("history.png", render_history_surface(&rc_eng, &sample, &pal, 1.25));
    let s5 = save_shot("overlay.png", render_overlay_shot(&rc_eng, &pal, 1.5));
    let s6 = save_shot("guide.png", render_guide_shot(&rc_eng, &pal, 1.5));
    let shots_ok = s1 && s2 && s3 && s4 && s5 && s6;

    // 6. Start real Python brain (`fake:demo`) on free loopback port, run live session w/ WinOverlayBackend
    let brain_log_path = out_dir.join("brain.log");
    let demo_outcome = run_live_demo_brain(&brain_log_path, overlay_shared);

    let (demo_status, planned_steps, said, port) = match demo_outcome {
        Ok((steps, msg, p)) => ("done".to_string(), steps, msg, p),
        Err((err, p)) => (format!("failed: {err}"), 0, None, p),
    };

    let ok = store_ok
        && pill_ok
        && disclosure_gate_held
        && hicon_ok
        && app_icon_ok
        && overlay_host_ok
        && window_ok
        && shots_ok
        && demo_status == "done";
    let elapsed = (started.elapsed().as_secs_f64() * 10.0).round() / 10.0;

    let mut json_map = Map::new();
    json_map.insert("ok".into(), json!(ok));
    json_map.insert("version".into(), json!(super::store::APP_VERSION));
    json_map.insert("store_roundtrip_ok".into(), json!(store_ok));
    json_map.insert("confirm_pill_guards_ok".into(), json!(pill_ok));
    json_map.insert("disclosure_gate_held".into(), json!(disclosure_gate_held));
    json_map.insert("tray_hicon_ok".into(), json!(hicon_ok));
    json_map.insert("app_icon_ok".into(), json!(app_icon_ok));
    json_map.insert("overlay_host_ok".into(), json!(overlay_host_ok));
    json_map.insert("ui_window_ok".into(), json!(window_ok));
    json_map.insert("port".into(), json!(port));
    json_map.insert("demo".into(), json!(demo_status));
    json_map.insert("planned_steps".into(), json!(planned_steps));
    if let Some(s) = said {
        json_map.insert("said".into(), json!(s));
    }
    json_map.insert("seconds".into(), json!(elapsed));
    json_map.insert("shots".into(), json!(shots_saved));

    let res_path = out_dir.join("result.json");
    let mut rendered = serde_json::to_string_pretty(&Value::Object(json_map)).unwrap_or_default();
    rendered.push('\n');
    let _ = fs::write(&res_path, rendered);
    if ok { 0 } else { 1 }
}

pub fn run_shot(name: &str, out_path: Option<&Path>, theme_name: Option<&str>) -> i32 {
    let _ = win::init();
    let engine = match D2DEngine::new() {
        Ok(e) => e,
        Err(e) => {
            eprintln!("D2DEngine::new failed: {e}");
            return 2;
        }
    };
    let pal = match theme_name.unwrap_or("light").to_ascii_lowercase().as_str() {
        "dark" => Palette::dark(),
        "hc" | "high-contrast" => Palette::for_mode(ThemeMode::HighContrast),
        _ => Palette::light(),
    };

    let now_ms = now_epoch_ms();
    let mut model = sample_model(now_ms);
    let low = name.trim().to_ascii_lowercase();
    let default_name = format!("voxis-shot-{low}.png");
    let target_path = out_path
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(&default_name));
    if let Some(parent) = target_path.parent()
        && !parent.as_os_str().is_empty()
    {
        let _ = fs::create_dir_all(parent);
    }

    let surface_res = match low.as_str() {
        "command_box" | "command-box" | "popover" => render_command_box_surface(&engine, &model, &pal, 1.5),
        "popover-demo" => {
            model.settings.provider = "Demo".into();
            model.settings.model = "demo".into();
            model.status = super::model::ConnectionStatus::Off;
            model.current = None;
            model.answer = None;
            model.saved_keys.clear();
            render_command_box_surface(&engine, &model, &pal, 1.5)
        }
        "onboarding" | "onboarding-agent" => {
            model.onboarding = OnboardingFlow::walked_to(OnboardingStep::Agent);
            render_onboarding_surface(&engine, &model, &pal, 1.25)
        }
        "onboarding-share" | "onboarding-disclosure" => {
            model.onboarding = OnboardingFlow::walked_to(OnboardingStep::Share);
            render_onboarding_surface(&engine, &model, &pal, 1.25)
        }
        "onboarding-permissions" => {
            model.onboarding = OnboardingFlow::walked_to(OnboardingStep::Permissions);
            render_onboarding_surface(&engine, &model, &pal, 1.25)
        }
        "onboarding-voice" => {
            model.onboarding = OnboardingFlow::walked_to(OnboardingStep::Voice);
            render_onboarding_surface(&engine, &model, &pal, 1.25)
        }
        "onboarding-practice" => {
            model.onboarding = OnboardingFlow::walked_to(OnboardingStep::Practice);
            render_onboarding_surface(&engine, &model, &pal, 1.25)
        }
        "settings" | "settings-general" => {
            model.settings_tab = SettingsTab::General;
            render_settings_surface(&engine, &model, &pal, 1.25)
        }
        "settings-voice" => {
            model.settings_tab = SettingsTab::Voice;
            render_settings_surface(&engine, &model, &pal, 1.25)
        }
        "settings-models" => {
            model.settings_tab = SettingsTab::Models;
            render_settings_surface(&engine, &model, &pal, 1.25)
        }
        "settings-safety" => {
            model.settings_tab = SettingsTab::Safety;
            render_settings_surface(&engine, &model, &pal, 1.25)
        }
        "settings-shortcuts" => {
            model.settings_tab = SettingsTab::Shortcuts;
            render_settings_surface(&engine, &model, &pal, 1.25)
        }
        "settings-privacy" => {
            model.settings_tab = SettingsTab::Privacy;
            render_settings_surface(&engine, &model, &pal, 1.25)
        }
        "settings-about" => {
            model.settings_tab = SettingsTab::About;
            render_settings_surface(&engine, &model, &pal, 1.25)
        }
        "history" => render_history_surface(&engine, &model, &pal, 1.25),
        "disclosure" => {
            let mut hits = HitMap::default();
            render_offscreen(&engine, DISCLOSURE_WIDTH, DISCLOSURE_HEIGHT, 1.25, |p| {
                paint_disclosure_dialog(p, &pal, &mut hits, &model, DISCLOSURE_WIDTH, DISCLOSURE_HEIGHT);
            })
        }
        "overlay" => render_overlay_shot(&engine, &pal, 1.5),
        "guide" => render_guide_shot(&engine, &pal, 1.5),
        other => {
            eprintln!("Unknown shot surface: {other}");
            return 2;
        }
    };

    match surface_res.and_then(|s| s.save_png(&engine, &target_path)) {
        Ok(()) => {
            println!("Saved {}", target_path.display());
            0
        }
        Err(e) => {
            eprintln!("shot failed: {e}");
            1
        }
    }
}

fn verify_isolated_stores(out_dir: &Path) -> bool {
    let settings_path = out_dir.join("settings.json");
    let s = AppSettings {
        mode: Mode::Drive,
        drive_consent: false,
        provider: "Anthropic".into(),
        model: "claude-sonnet-4-6".into(),
        ..Default::default()
    };
    if s.save_to(&settings_path).is_err() {
        return false;
    }
    let loaded = AppSettings::load_from(&settings_path);
    if loaded.mode == Mode::Drive {
        // Without drive_consent, loading clamps Drive down to Background
        return false;
    }

    let hist_path = out_dir.join("history.json");
    let mut h = HistoryStore::new(hist_path);
    let Ok(BrainEvent::TaskUpdated(tu)) = BrainEvent::parse(
        r#"{"type":"task.updated","data":{"task_id":"st1","state":"done","title":"Self-test sample","notes":["ok"]}}"#,
    ) else {
        return false;
    };
    h.update_task(&tu, None, "dry-run", 1_700_000_000_000);
    if h.tasks.len() != 1 || h.save().is_err() {
        return false;
    }

    let mut mem = MemoryStore::new(out_dir.join("memory"));
    mem.record("Open Notepad");
    mem.record("Remember my sk-ant-api03-1234567890abcdef token");
    mem.save().is_ok() && !mem.context().contains("sk-ant-")
}

fn verify_confirm_pill_guards() -> bool {
    let mut b = super::draw::BuddyModel::new(Point2::new(140.0, 150.0));
    b.request_confirm("c1", "Click Send", 3.0, 10.0);

    // 1. Reject synthetic injected event
    b.answer_confirm(true, ConfirmSource::Click, EVENT_TAG as usize, 12.0);
    if !b.confirm_replies.is_empty() {
        return false;
    }
    // 2. Reject Return / Space keyboard shortcuts
    b.answer_confirm(true, ConfirmSource::Key, 0, 12.0);
    if !b.confirm_replies.is_empty() {
        return false;
    }
    // 3. Reject premature approve click during 0.5s settle guard
    b.answer_confirm(true, ConfirmSource::Click, 0, 10.2);
    if !b.confirm_replies.is_empty() {
        return false;
    }
    // 4. Hover pauses countdown, Esc cancels immediately
    b.hover_confirm(true, 11.0);
    let rem1 = b.confirm.as_ref().map(|c| c.remaining(12.0)).unwrap_or(0.0);
    if (rem1 - 2.0).abs() > 0.05 {
        return false;
    }
    b.answer_confirm(false, ConfirmSource::Key, 0, 12.0);
    b.confirm_replies == vec![("c1".to_string(), false)]
}

fn render_overlay_shot(engine: &D2DEngine, pal: &Palette, scale: f32) -> Result<RenderSurface, String> {
    let w = 680.0;
    let h = 260.0;
    let mut sh = OverlayShared::new();
    sh.buddy.visible = true;
    sh.buddy.pose.tip = Point2::new(280.0 * scale as f64, 155.0 * scale as f64);
    sh.buddy
        .set_state(BuddyState::Waiting, Some("Waiting for you".into()), 10.5);
    sh.buddy.say(
        "I found the Search box and typed your query.\nApprove clicking Submit below or press Esc.",
        10.5,
    );
    sh.buddy.request_confirm("selftest-c1", "Click Submit", 3.0, 11.8);
    sh.buddy.pose.time = 12.5;

    let bounds_px = Rect2::new(0.0, 0.0, (w * scale) as f64, (h * scale) as f64);
    let summary = "Click Submit";
    let (pw, ph) = confirm_pill_size(engine, summary, 2.3);
    render_offscreen(engine, w, h, scale, |p| {
        p.fill_rect(super::render::FRect::new(0.0, 0.0, w, h), pal.canvas);
        paint_buddy_surface(p, pal, &mut sh, bounds_px, scale);
        if let Some(conf) = sh.buddy.confirm.clone() {
            let mut pill_surf_hits = HitMap::default();
            paint_confirm_pill(p, pal, &conf, 12.5, pw, ph, &mut pill_surf_hits);
        }
    })
}

fn render_guide_shot(engine: &D2DEngine, pal: &Palette, scale: f32) -> Result<RenderSurface, String> {
    let w = 860.0;
    let h = 480.0;
    let shared = Arc::new(Mutex::new(OverlayShared::new()));
    let mut backend = WinOverlayBackend::new(shared.clone());
    let mapping = Mapping {
        region: [0.0, 0.0, (w * scale) as f64, (h * scale) as f64],
        frame: [w as u32, h as u32],
    };

    let mut hl = DrawCommand::new(DrawShape::Highlight);
    hl.id = Some("hl1".into());
    hl.nums = vec![220, 120, 320, 130];
    hl.keep = true;

    let mut circle = DrawCommand::new(DrawShape::Circle);
    circle.id = Some("c1".into());
    circle.nums = vec![310, 185, 32];
    circle.keep = true;

    let mut step = DrawCommand::new(DrawShape::Step);
    step.id = Some("s1".into());
    step.nums = vec![258, 150];
    step.step = Some(1);
    step.keep = true;

    let mut arrow = DrawCommand::new(DrawShape::Arrow);
    arrow.id = Some("a1".into());
    arrow.nums = vec![110, 75, 274, 168];
    arrow.keep = true;

    let mut label = DrawCommand::new(DrawShape::Label);
    label.id = Some("l1".into());
    label.nums = vec![362, 170];
    label.text = Some("Click Export PDF".into());
    label.keep = true;

    let mut bx = DrawCommand::new(DrawShape::Box);
    bx.id = Some("b1".into());
    bx.nums = vec![560, 260, 210, 56];
    bx.keep = true;

    let mut card = DrawCommand::new(DrawShape::Card);
    card.id = Some("card1".into());
    card.nums = vec![36, 330];
    card.text = Some("Guide Preview\nPress Esc twice any time to clear annotations.".into());
    card.keep = true;

    for cmd in [hl, circle, step, arrow, label, bx, card] {
        let _ = backend.on_draw_line(&cmd, None, Some(&mapping));
    }
    if let Ok(BrainEvent::InkDraw(ink)) = BrainEvent::parse(
        r#"{"type":"ink.draw","data":{"shape":"rect","params":{"x":580,"y":90,"w":190,"h":90},"color":"sky"}}"#,
    ) {
        backend.on_ink_draw(&ink);
    }

    let bounds_px = Rect2::new(0.0, 0.0, (w * scale) as f64, (h * scale) as f64);
    let mut hits = HitMap::default();
    let guard = shared.lock().map_err(|_| "lock poisoned".to_string())?;
    let t = guard.now() + 1.0;
    render_offscreen(engine, w, h, scale, |p| {
        p.fill_rect(super::render::FRect::new(0.0, 0.0, w, h), pal.canvas);
        paint_draw_board(
            p,
            pal,
            &guard.board,
            &mut hits,
            bounds_px,
            scale,
            t,
            Point2::new(0.0, 0.0),
            true,
        );
    })
}

fn run_live_demo_brain(
    log_path: &Path,
    overlay_shared: Arc<Mutex<OverlayShared>>,
) -> Result<(usize, Option<String>, u16), (String, u16)> {
    let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| (e.to_string(), 0))?;
    let addr: SocketAddr = listener.local_addr().map_err(|e| (e.to_string(), 0))?;
    let port = addr.port();
    drop(listener);

    let python = find_python_exe().ok_or_else(|| ("Python interpreter not found".to_string(), port))?;
    let token = owner::random_hex().map_err(|e| (e, port))?;
    let mut cmd = build_brain_command(&python, addr, &token, "fake:demo", None, &BTreeMap::new());
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());

    let mut child = cmd.spawn().map_err(|e| (format!("spawn brain: {e}"), port))?;
    let log_file = Arc::new(Mutex::new(File::create(log_path).ok()));
    let mut readers = Vec::new();
    if let Some(out) = child.stdout.take() {
        let lf = log_file.clone();
        readers.push(thread::spawn(move || {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                if let Ok(mut g) = lf.lock()
                    && let Some(f) = g.as_mut()
                {
                    let _ = writeln!(f, "[stdout] {line}");
                }
            }
        }));
    }
    if let Some(err) = child.stderr.take() {
        let lf = log_file.clone();
        readers.push(thread::spawn(move || {
            for line in BufReader::new(err).lines().map_while(Result::ok) {
                if let Ok(mut g) = lf.lock()
                    && let Some(f) = g.as_mut()
                {
                    let _ = writeln!(f, "[stderr] {line}");
                }
            }
        }));
    }

    // Wait for brain TCP listen (up to 25s)
    let wait_until = Instant::now() + Duration::from_secs(25);
    while Instant::now() < wait_until {
        if let Ok(Some(st)) = child.try_wait() {
            for r in readers {
                let _ = r.join();
            }
            return Err((format!("brain exited early: {st}"), port));
        }
        if crate::brain::listening(addr) {
            break;
        }
        thread::sleep(Duration::from_millis(120));
    }

    let url = owner::url(addr);
    let session_res = (|| -> Result<(usize, Option<String>), String> {
        let transport = WsTransport::connect(&url, Duration::from_secs(5))?;
        let mut backends = Backends::new(
            Box::new(FakeCapture::new()),
            Box::new(FakeAccessibility::default()),
            Box::new(FakeInput::default()),
            Box::new(FakeProbe::default()),
        );
        backends.shell = Box::new(FakeShell::default());
        backends.audio = Box::new(FakeAudio::default());
        backends.overlay = Box::new(WinOverlayBackend::new(overlay_shared));

        let mut cfg = ClientConfig::new(crate::CLIENT_NAME);
        cfg.mode = Mode::DryRun;
        cfg.confirm = ConfirmPolicy::Prompt;
        cfg.owner_token = Some(token);
        cfg.draw_enabled = true;
        cfg.draw_visible = false;

        let mut client = Client::new(cfg, transport, backends);
        let _created = client.start(Duration::from_secs(10))?;
        client.send_text_options("open notepad", true, false, false)?;

        let deadline = Instant::now() + Duration::from_secs(25);
        let mut planned_steps = 0usize;
        let mut said: Option<String> = None;

        while Instant::now() < deadline {
            let _ = client.capture_once();
            let _ = client.poll_overlay();
            match client.pump(Duration::from_millis(50))? {
                Some(BrainEvent::Commands(cmds)) => {
                    planned_steps += cmds.cmds.len();
                }
                Some(BrainEvent::Say(Say { text })) => {
                    said = Some(text);
                }
                Some(BrainEvent::TaskUpdated(tu)) => {
                    if let Some(note) = tu.notes.as_ref().and_then(|v| v.last())
                        && said.is_none()
                    {
                        said = Some(note.clone());
                    }
                    if tu.state != "active" {
                        return Ok((planned_steps.max(1), said));
                    }
                }
                Some(BrainEvent::Error(e)) => {
                    return Err(format!("brain error: {}", e.message));
                }
                _ => {}
            }
        }
        Err("demo task timed out".into())
    })();

    // Terminate brain cleanly via stdin drop + kill fallback
    drop(child.stdin.take());
    thread::sleep(Duration::from_millis(200));
    let _ = child.kill();
    let _ = child.wait();
    for r in readers {
        let _ = r.join();
    }

    match session_res {
        Ok((s, say)) => Ok((s, say, port)),
        Err(e) => Err((e, port)),
    }
}

trait ShotModelExt {
    fn clone_for_shot(&self) -> AppModel;
}

impl ShotModelExt for AppModel {
    fn clone_for_shot(&self) -> AppModel {
        let mut m = AppModel::new(
            self.settings.clone(),
            HistoryStore::new(PathBuf::from("shot-hist.json")),
            MemoryStore::new(PathBuf::from("shot-mem")),
        );
        m.history.tasks = self.history.tasks.clone();
        m.now_ms = self.now_ms;
        m.status = self.status.clone();
        m.buddy_state = self.buddy_state;
        m.current = self.current.clone();
        m.answer = self.answer.clone();
        m.saved_keys = self.saved_keys.clone();
        m.agent_accounts = self.agent_accounts.clone();
        m.audio_devices = self.audio_devices.clone();
        m.voices = self.voices.clone();
        m.app_choices = self.app_choices.clone();
        m.app_notes = self.app_notes.clone();
        m.readiness = self.readiness.clone();
        m
    }
}
