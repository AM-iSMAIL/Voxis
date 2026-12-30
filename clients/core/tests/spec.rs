//! The Rust protocol against protocol/voxis-protocol.v1.json: the same
//! events in each direction, client payloads with only spec keys and every
//! required key, and every brain example parses.

use std::collections::BTreeSet;
use std::path::PathBuf;

use serde_json::{Value, json};
use voxis_client_core::media::HEADER_BYTES;
use voxis_client_core::privacy::{AxNode, CaptureScope, TargetBinding, element_table};
use voxis_client_core::protocol::*;

fn spec() -> Value {
    let mut dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    loop {
        let p = dir.join("protocol/voxis-protocol.v1.json");
        if p.is_file() {
            return serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap();
        }
        assert!(dir.pop(), "protocol/voxis-protocol.v1.json not found");
    }
}

fn events(spec: &Value, direction: &str) -> BTreeSet<String> {
    spec["$defs"]
        .as_object()
        .unwrap()
        .values()
        .filter(|d| d["x-direction"] == direction)
        .flat_map(|d| d["x-events"].as_array().cloned().unwrap_or_default())
        .map(|e| e.as_str().unwrap().to_string())
        .collect()
}

fn keys_fit(spec: &Value, def: &str, payload: &impl serde::Serialize) {
    let v = serde_json::to_value(payload).unwrap();
    let schema = &spec["$defs"][def];
    let props: BTreeSet<&str> = schema["properties"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    let keys: BTreeSet<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
    assert!(
        keys.is_subset(&props),
        "{def}: {:?} not in the spec",
        keys.difference(&props).collect::<Vec<_>>()
    );
    for r in schema["required"].as_array().into_iter().flatten() {
        assert!(keys.contains(r.as_str().unwrap()), "{def}: missing required {r}");
    }
}

#[test]
fn same_events_media_header_and_modes() {
    let s = spec();
    let c2b: BTreeSet<String> = CLIENT_TO_BRAIN.iter().map(|e| e.to_string()).collect();
    let b2c: BTreeSet<String> = BRAIN_TO_CLIENT.iter().map(|e| e.to_string()).collect();
    assert_eq!(c2b, events(&s, "client-to-brain"));
    assert_eq!(b2c, events(&s, "brain-to-client"));
    assert_eq!(s["x-media"]["header_bytes"], json!(HEADER_BYTES));
    assert_eq!(s["x-default-mode"], json!(Mode::default().as_str()));
    // Every mode of the spec, guide included (the client refuses to act in guide).
    let modes: Vec<String> = [Mode::DryRun, Mode::Background, Mode::Drive, Mode::Guide]
        .iter()
        .map(|m| m.as_str().into())
        .collect();
    assert_eq!(s["x-modes"], json!(modes));
    assert_eq!(s["x-endpoint"]["default_url"], json!(DEFAULT_BRAIN_URL));
    for cap in CAPABILITIES {
        assert!(s["x-capabilities"].as_array().unwrap().contains(&json!(cap)));
    }
    for cap in ALL_CAPABILITIES {
        assert!(s["x-capabilities"].as_array().unwrap().contains(&json!(cap)));
    }
}

#[test]
fn client_payloads_fit_the_spec() {
    let s = spec();
    let display = DisplayInfo {
        id: 1,
        width_pt: 1280.0,
        height_pt: 800.0,
        scale: 1.0,
        origin: [0.0, 0.0],
    };
    keys_fit(&s, "Display", &display);
    keys_fit(
        &s,
        "SessionCreate",
        &SessionCreate {
            client: "voxis-windows/0.1".into(),
            displays: vec![display],
            modes: vec![Mode::DryRun, Mode::Background],
            mode: Mode::Background,
            input_backend: "uia".into(),
            target_app: Some("FixtureApp".into()),
            capabilities: CAPABILITIES.iter().map(|c| c.to_string()).collect(),
            drive_consent: None,
            capture: Some("app".into()),
            confirmations: Some(true),
            platform: Some("windows".into()),
            app_notes: Some(false),
            owner_nonce: Some("0123456789abcdef".repeat(4)),
            owner_proof: Some("7fcdee8bc5f418001bcb07bab6ea024d0e2c3cb2f9905b11fc819da9d0309926".into()),
        },
    );
    let platforms: Vec<&str> = s["$defs"]["SessionCreate"]["properties"]["platform"]["enum"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p.as_str().unwrap())
        .collect();
    assert_eq!(platforms, PLATFORMS);
    keys_fit(
        &s,
        "FrameMeta",
        &FrameMeta {
            seq: 1,
            width: 2,
            height: 3,
            display: 1,
            scale: 1.0,
            changed_rect: Some(vec![]),
            region: Some([0.0; 4]),
            windows: Some(1),
            captured: Some(0.5),
        },
    );
    keys_fit(&s, "CommandResults", &CommandResults { results: vec![] });
    keys_fit(
        &s,
        "CommandResult",
        &CommandResult {
            cmd_id: "c".into(),
            ok: false,
            at: 1.0,
            error: Some("stale_target".into()),
            observed: Some(json!({})),
        },
    );
    keys_fit(
        &s,
        "InputNack",
        &InputNack {
            scope: NackScope::Escape,
            cmd_ids: vec![],
            released: vec![],
        },
    );
    keys_fit(
        &s,
        "ConfirmReply",
        &ConfirmReply {
            confirm_id: "c".into(),
            approved: false,
        },
    );
    keys_fit(
        &s,
        "ClientState",
        &ClientState {
            held: vec![],
            frontmost_app: None,
            frontmost_bundle: Some("com.example.App".into()),
            pointer: Point { x: 1.0, y: 2.0 },
            drive_consent: Some(false),
            ax_focus: Some(
                serde_json::to_value(AxFocus {
                    role: "button".into(),
                    title: "Save".into(),
                    context: Some("toolbar".into()),
                    after_cmd: Some("c1".into()),
                })
                .unwrap(),
            ),
            frames_held: Some("secure_field".into()),
            frames_held_since: Some(1.25),
            media: Some("playing: Demo Track".into()),
        },
    );
    let me = TargetBinding { pid: 1, start_time: 2 };
    let node = AxNode {
        role: "button".into(),
        title: Some("Go".into()),
        enabled: false,
        owner: Some(me),
        rect: [1, 1, 4, 4],
        ..Default::default()
    };
    let (els, _) = element_table(&[node], me, [10, 10]);
    keys_fit(&s, "AXElement", &els[0]);
    let (els, _) = element_table(&dialog_tree(), me, [128, 96]);
    assert!(els.iter().any(|e| e.dialog.is_some()));
    for e in &els {
        keys_fit(&s, "AXElement", e);
    }
    keys_fit(
        &s,
        "AXElements",
        &AxElements {
            table: "t1".into(),
            frame_seq: 1,
            frame: [10, 10],
            elements: Some(els.clone()),
            truncated: Some(true),
            unchanged: None,
        },
    );
    keys_fit(
        &s,
        "AXResult",
        &AxResult {
            query_id: "q".into(),
            app: None,
            elements: els,
            windows: Some(vec![[0, 0, 100, 100]]),
            frame: Some([10, 10]),
        },
    );
    keys_fit(
        &s,
        "InputTextAppend",
        &InputTextAppend {
            text: "hi".into(),
            replay: Some(false),
            routine_only: Some(false),
            spoken: Some(false),
        },
    );
    keys_fit(
        &s,
        "MemorySet",
        &MemorySet {
            text: "prefer ctrl+s".into(),
        },
    );
    let step = RoutineStep {
        action: RoutineAction::Press,
        role: Some("button".into()),
        label: Some("Save".into()),
        word: None,
    };
    keys_fit(&s, "RoutineStep", &step);
    let plan = RoutinePlan {
        request: "save file".into(),
        target: "FixtureApp".into(),
        steps: vec![step],
    };
    keys_fit(&s, "RoutinePlan", &plan);
    keys_fit(
        &s,
        "RoutinesSet",
        &RoutinesSet {
            routines: vec![Routine {
                name: "Save".into(),
                plan,
            }],
        },
    );
    keys_fit(&s, "AnswerInsert", &AnswerInsert { text: "Summary".into() });
    keys_fit(
        &s,
        "DrawEvent",
        &DrawEvent {
            kind: DrawKind::Cleared,
            ids: Some(vec!["step1".into()]),
            by: Some(DrawBy::User),
        },
    );
    keys_fit(
        &s,
        "LiveStart",
        &LiveStart {
            provider: Some("gemini-live".into()),
            speak: Some(true),
        },
    );
    keys_fit(
        &s,
        "TaskAction",
        &TaskAction {
            task_id: TaskId::Int(7),
        },
    );
    keys_fit(&s, "Empty", &Empty {});
    assert_eq!(serde_json::to_value(NackScope::UserInput).unwrap(), json!("user-input"));
    let _ = CaptureScope::FullScreen { display: 1 };
}

#[test]
fn parses_all_15_brain_events_with_protocol_v1_fields() {
    let cases = vec![
        (
            ev::SESSION_CREATED,
            json!({"session": "s1", "brain": "voxis/1.0", "capabilities": ["draw", "routines"], "routines": true}),
        ),
        (
            ev::LABEL_UPDATED,
            json!({"label": "Working", "detail": "Clicking Save"}),
        ),
        (
            ev::COMMANDS,
            json!({
                "turn": "t1",
                "frame_seq": 4,
                "cmds": [{
                    "cmd_id": "c1",
                    "line": "copy 1 2 3 4",
                    "ax_only": true,
                    "image": {"png": "AA==", "width": 3, "height": 4}
                }]
            }),
        ),
        (
            ev::SAFETY_STARTED,
            json!({"cmd_id": "c1", "target": {"x": 10.0, "y": 20.0, "display": 1}, "frame_seq": 4}),
        ),
        (
            ev::SAFETY_FINISHED,
            json!({"cmd_id": "c1", "risk": 0.1, "outcome": "allow", "reason": "safe", "withdrawn": false}),
        ),
        (
            ev::CONFIRM_REQUEST,
            json!({"confirm_id": "cf1", "cmd_id": "c1", "summary": "Delete?", "countdown_s": 10.0}),
        ),
        (
            ev::INK_DRAW,
            json!({"shape": "circle", "params": {"x": 10, "y": 20, "r": 30}, "color": "#FF0000", "ttl_ms": 1500}),
        ),
        (ev::SAY, json!({"text": "Done"})),
        (
            ev::TASK_UPDATED,
            json!({"task_id": 1, "state": "done", "title": "Save", "notes": ["step 1"], "routine": {"name": "r"}, "origin": "user"}),
        ),
        (
            ev::CLOCK_REPORT,
            json!({"cmd_id": "c1", "obs": 1.0, "net": 2.0, "inf": 3.0, "line": 4.0, "disp": 5.0, "app": 6.0, "fb": 7.0}),
        ),
        (
            ev::ERROR,
            json!({"code": "stt_failed", "message": "unintelligible", "speech_fallback": true}),
        ),
        (
            ev::LIVE_STATE,
            json!({"on": true, "provider": "gemini-live", "fps": 1.0, "audio_rate": 24000}),
        ),
        (
            ev::LIVE_TRANSCRIPT,
            json!({"role": "agent", "text": "Hello", "final": true}),
        ),
        (
            ev::LIVE_ACTIVITY,
            json!({"who": "user", "active": true, "interrupted": false}),
        ),
        (ev::AX_QUERY, json!({"query_id": "q1", "app": "FixtureApp"})),
    ];
    assert_eq!(cases.len(), BRAIN_TO_CLIENT.len());
    for (kind, data) in cases {
        let env = json!({"type": kind, "id": "e", "session": "s1", "ts": 1.0, "data": data});
        let parsed = BrainEvent::parse(&env.to_string()).unwrap_or_else(|e| panic!("{kind}: {e}"));
        match (kind, &parsed) {
            (ev::SESSION_CREATED, BrainEvent::SessionCreated(s)) => assert_eq!(s.routines, Some(true)),
            (ev::COMMANDS, BrainEvent::Commands(c)) => {
                assert_eq!(c.turn.as_deref(), Some("t1"));
                assert_eq!(c.cmds[0].ax_only, Some(true));
                assert_eq!(c.cmds[0].frame_seq, Some(4));
                assert_eq!(c.cmds[0].image.as_ref().map(|p| p.png.as_str()), Some("AA=="));
            }
            (ev::TASK_UPDATED, BrainEvent::TaskUpdated(t)) => {
                assert_eq!(t.notes.as_ref().unwrap(), &vec!["step 1".to_string()]);
                assert_eq!(t.origin.as_deref(), Some("user"));
            }
            _ => {}
        }
    }
    // Single-string TaskUpdated.notes compatibility check.
    let single_note = json!({
        "type": ev::TASK_UPDATED, "id": "e", "session": "s1", "ts": 1.0,
        "data": {"task_id": 2, "state": "active", "title": "Note", "notes": "only note"}
    });
    match BrainEvent::parse(&single_note.to_string()).unwrap() {
        BrainEvent::TaskUpdated(t) => assert_eq!(t.notes, Some(vec!["only note".into()])),
        other => panic!("{other:?}"),
    }
}

#[test]
fn every_brain_example_parses() {
    let s = spec();
    let mut parsed = 0;
    for (name, def) in s["$defs"].as_object().unwrap() {
        if def["x-direction"] != "brain-to-client" {
            continue;
        }
        for kind in def["x-events"].as_array().into_iter().flatten() {
            for example in def["examples"].as_array().into_iter().flatten() {
                let env = json!({"type": kind, "id": "e", "session": "s", "ts": 1.0, "data": example});
                BrainEvent::parse(&env.to_string()).unwrap_or_else(|e| panic!("{name} {kind}: {e}"));
                parsed += 1;
            }
        }
    }
    assert!(parsed >= 15);
}

/// A window with a "Delete report?" dialog, as the Windows and Linux
/// mappings hand it to the core (owner pid 1, start time 2), in a 128x96
/// frame (the Python brain tests' screen).
fn dialog_tree() -> Vec<AxNode> {
    let me = TargetBinding { pid: 1, start_time: 2 };
    let node = |role: &str, title: &str, rect: [i64; 4], children: Vec<AxNode>| AxNode {
        role: role.into(),
        title: Some(title.into()),
        enabled: true,
        owner: Some(me),
        rect,
        children,
        ..Default::default()
    };
    let mut dialog = node(
        "window",
        "Delete report?",
        [20, 20, 90, 60],
        vec![
            node(
                "text",
                "Report 12 will be deleted. This cannot be undone.",
                [24, 28, 80, 8],
                vec![],
            ),
            node("button", "OK", [30, 60, 24, 8], vec![]),
            node("button", "Cancel", [60, 60, 24, 8], vec![]),
        ],
    );
    dialog.dialog = true;
    vec![node(
        "window",
        "Reports",
        [0, 0, 128, 96],
        vec![node("button", "New report", [2, 2, 30, 8], vec![]), dialog],
    )]
}

/// The element table the Windows and Linux clients send for `dialog_tree`
/// is the one the Python brain's tests feed the safety gate and routine
/// replay (tests/test_gate_rust_dialog.py): the two sides agree on the
/// `dialog` field.
#[test]
fn dialog_elements_match_the_shared_fixture() {
    let mut dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    dir.push("fixtures/dialog_elements.json");
    let me = TargetBinding { pid: 1, start_time: 2 };
    let (els, truncated) = element_table(&dialog_tree(), me, [128, 96]);
    let got = json!({ "frame": [128, 96], "truncated": truncated, "elements": els });
    let want: Value = serde_json::from_str(&std::fs::read_to_string(&dir).unwrap()).unwrap();
    assert_eq!(got, want, "regenerate {} from this test's output", dir.display());
}
