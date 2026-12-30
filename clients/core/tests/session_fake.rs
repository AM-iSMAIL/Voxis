//! A whole client session against a scripted brain in memory, with the fake
//! OS backends. Nothing on this machine is captured or touched.

use std::time::{Duration, Instant};

use serde_json::{Value, json};
use voxis_client_core::backend::{AxAction, Input};
use voxis_client_core::fakes::{self, FakeHandles};
use voxis_client_core::media;
use voxis_client_core::plan::PlannedEvent;
use voxis_client_core::privacy::{AxNode, CaptureScope, TargetBinding};
use voxis_client_core::protocol::*;
use voxis_client_core::safety::{ConfirmPolicy, Decision, UserEvent, UserEventKind};
use voxis_client_core::transport::{Incoming, MemTransport, Transport, mem_pair};
use voxis_client_core::{Client, ClientConfig};

const APP: TargetBinding = TargetBinding {
    pid: 4242,
    start_time: 1,
};
const T: Duration = Duration::from_millis(200);

struct Brain(MemTransport);

impl Brain {
    fn say(&mut self, kind: &str, data: Value) {
        let env = json!({"type": kind, "id": "evt_b", "session": "s_1", "ts": 1.0, "data": data});
        self.0.send_text(env.to_string()).unwrap();
    }
    /// The next text event from the client (binary frames are returned as `media`).
    fn next(&mut self) -> (String, Value) {
        match self.0.recv(T).unwrap().expect("client sent nothing") {
            Incoming::Text(t) => {
                let v: Value = serde_json::from_str(&t).unwrap();
                (v["type"].as_str().unwrap().to_string(), v["data"].clone())
            }
            Incoming::Binary(b) => {
                let (kind, ts, seq, _) = media::decode(&b).unwrap();
                ("media".into(), json!({"kind": kind as u8, "ts": ts, "seq": seq}))
            }
            Incoming::Closed => panic!("closed"),
        }
    }
    fn expect(&mut self, kind: &str) -> Value {
        let (k, d) = self.next();
        assert_eq!(k, kind, "{d}");
        d
    }
    fn idle(&mut self) -> bool {
        self.0.recv(Duration::from_millis(20)).unwrap().is_none()
    }
}

fn session(mode: Mode, private: bool) -> (Client<MemTransport>, Brain, FakeHandles) {
    let (client_end, brain_end) = mem_pair();
    let (backends, handles) = fakes::backends(private.then_some(APP));
    let mut cfg = ClientConfig::new("voxis-test/0.1");
    cfg.mode = mode;
    if private {
        cfg.scope = CaptureScope::Private {
            display: 1,
            binding: APP,
            name: "FixtureApp".into(),
        };
    }
    let mut brain = Brain(brain_end);
    brain.say("session.created", json!({"session": "s_1", "brain": "voxis/0.2"}));
    let mut c = Client::new(cfg, client_end, backends);
    c.start(Duration::from_secs(1)).unwrap();
    let create = brain.expect("session.create");
    assert_eq!(create["mode"], json!(mode.as_str()));
    (c, brain, handles)
}

fn command(brain: &mut Brain, c: &mut Client<MemTransport>, cmds: Value) -> Vec<Value> {
    brain.say("computer.commands", json!({ "cmds": cmds }));
    c.pump(T).unwrap();
    brain.expect("computer.command.results")["results"]
        .as_array()
        .unwrap()
        .clone()
}

fn button(title: &str, rect: [i64; 4], enabled: bool) -> AxNode {
    AxNode {
        role: "button".into(),
        title: Some(title.into()),
        enabled,
        owner: Some(APP),
        rect,
        ..Default::default()
    }
}

#[test]
fn frames_say_they_were_captured_after_the_inputs_before_them() {
    // The brain's settle counts a frame captured after a command's `at` as
    // showing that command, even when the frame beats the acknowledgement.
    let (mut c, mut brain, _h) = session(Mode::DryRun, false);
    assert!(c.capture_once().unwrap());
    brain.expect("media");
    let first = brain.expect("media.frame.meta")["captured"].as_f64().unwrap();
    let r = command(
        &mut brain,
        &mut c,
        json!([{"cmd_id": "c1", "line": "click 640 360", "frame_seq": 1, "mode": "dry-run"}]),
    );
    let at = r[0]["at"].as_f64().unwrap();
    assert!(first <= at);
    std::thread::sleep(Duration::from_millis(2));
    assert!(c.capture_once().unwrap());
    let ts = brain.expect("media")["ts"].as_f64().unwrap();
    let captured = brain.expect("media.frame.meta")["captured"].as_f64().unwrap();
    assert!(at < captured && captured <= ts, "{at} < {captured} <= {ts}");
}

#[test]
fn commands_inherit_the_batch_frame_unless_they_name_their_own() {
    let (mut c, mut brain, h) = session(Mode::DryRun, false);
    assert!(c.capture_once().unwrap());
    assert_eq!(brain.expect("media")["seq"], 1);
    brain.expect(ev::FRAME_META);
    let mut send = |batch| {
        brain.say(ev::COMMANDS, batch);
        c.pump(T).unwrap();
        brain.expect(ev::COMMAND_RESULTS)["results"].take()
    };

    let results = send(json!({"frame_seq": 1, "cmds": [
        {"cmd_id": "batch", "line": "click 10 20"},
        {"cmd_id": "legacy", "line": "click 10 20", "seq": 99},
        {"cmd_id": "own", "line": "click 10 20", "frame_seq": 0, "seq": 1}
    ]}));
    assert_eq!(results[0]["ok"], true, "{results}");
    assert_eq!(results[0]["observed"]["planned"][0], "mouse_move 10.5 20.5");
    assert_eq!(results[1]["ok"], true);
    assert_eq!(results[2]["error"], "no_frame_mapping");

    let results = send(json!({"frame_seq": 99, "cmds": [
        {"cmd_id": "override", "line": "click 10 20", "frame_seq": 1},
        {"cmd_id": "unavailable", "line": "click 10 20", "seq": 1}
    ]}));
    assert_eq!(results[0]["ok"], true);
    assert_eq!(results[1]["error"], "no_frame_mapping");

    let results = send(json!({"cmds": [
        {"cmd_id": "legacy_seq", "line": "click 10 20", "seq": 1},
        {"cmd_id": "missing", "line": "click 10 20"}
    ]}));
    assert_eq!(results[0]["ok"], true);
    assert_eq!(results[1]["error"], "no_frame_mapping");
    assert!(h.posted.borrow().is_empty());
}

#[test]
fn full_screen_dry_run_plans_and_posts_nothing() {
    let (mut c, mut brain, h) = session(Mode::DryRun, false);
    assert!(c.capture_once().unwrap());
    assert_eq!(brain.expect("media")["seq"], json!(1));
    let meta = brain.expect("media.frame.meta");
    assert_eq!((meta["width"].clone(), meta.get("region")), (json!(1280), None));
    assert!(brain.idle(), "no element table without a bound target");
    let r = command(
        &mut brain,
        &mut c,
        json!([
            {"cmd_id": "c1", "line": "click 640 360", "frame_seq": 1, "mode": "dry-run"},
            {"cmd_id": "c2", "line": "type \"hello\"", "frame_seq": 1, "mode": "dry-run"},
            {"cmd_id": "c3", "line": "say \"hi\"", "frame_seq": 1, "mode": "dry-run"},
            {"cmd_id": "c4", "line": "click 640 360", "frame_seq": 99, "mode": "dry-run"},
            {"cmd_id": "c5", "line": "click 640 360", "frame_seq": 1, "mode": "drive"},
            {"cmd_id": "c6", "line": "press #1", "frame_seq": 1, "mode": "dry-run", "element": {"table": "t1", "n": 1}},
        ]),
    );
    assert_eq!(r[0]["observed"]["via"], json!("dry-run"));
    assert_eq!(
        r[0]["observed"]["planned"],
        json!(["mouse_move 640.5 360.5", "mouse_down left", "mouse_up left"])
    );
    assert_eq!(r[1]["observed"]["planned"], json!(["unicode 5 chars"]));
    assert_eq!(r[2]["observed"]["via"], json!("noop"));
    assert_eq!(r[3]["error"], json!("no_frame_mapping"));
    assert!(r[4]["error"].as_str().unwrap().starts_with("bad_command: mode drive"));
    assert_eq!(r[5]["error"], json!("no_target_app"));
    assert!(h.posted.borrow().is_empty(), "dry-run never posts");
    assert!(h.ax_reads.borrow().is_empty(), "no app is read without a target");
}

#[test]
fn confirmations_are_denied_and_queries_never_read_other_apps() {
    let (mut c, mut brain, h) = session(Mode::DryRun, false);
    assert_eq!(c.cfg.confirm, ConfirmPolicy::Deny);
    brain.say(
        "confirm.request",
        json!({"confirm_id": "k1", "cmd_id": "c1", "summary": "press return (send)", "countdown_s": 60}),
    );
    c.pump(T).unwrap();
    assert_eq!(
        brain.expect("confirm.reply"),
        json!({"confirm_id": "k1", "approved": false})
    );
    brain.say("ax.query", json!({"query_id": "q1"}));
    c.pump(T).unwrap();
    assert_eq!(
        brain.expect("ax.result"),
        json!({"query_id": "q1", "app": null, "elements": []})
    );
    assert!(h.ax_reads.borrow().is_empty());
}

#[test]
fn private_background_session_acts_on_the_target_without_the_pointer() {
    let (client_end, brain_end) = mem_pair();
    let (backends, h) = fakes::backends(Some(APP));
    let mut cfg = ClientConfig::new("voxis-test/0.1");
    cfg.mode = Mode::Background;
    cfg.scope = CaptureScope::Private {
        display: 1,
        binding: APP,
        name: "FixtureApp".into(),
    };
    let mut brain = Brain(brain_end);
    brain.say("session.created", json!({"session": "s_1", "brain": "voxis/0.2"}));
    let mut c = Client::new(cfg, client_end, backends);
    c.start(Duration::from_secs(1)).unwrap();
    let create = brain.expect("session.create");
    let caps = create["capabilities"].as_array().unwrap();
    assert!(caps.contains(&json!("ax.query")) && caps.contains(&json!("ax.elements")));
    h.tree.borrow_mut().extend([
        button("Search", [600, 300, 80, 30], true),
        button("Later", [100, 100, 80, 30], false),
    ]);
    assert!(c.capture_once().unwrap());
    brain.expect("media");
    let meta = brain.expect("media.frame.meta");
    assert_eq!(meta["region"], json!([92.0, 92.0, 816.0, 516.0]));
    assert_eq!(meta["windows"], json!(1));
    let table = brain.expect("ax.elements");
    assert_eq!(table["table"], json!("t1"));
    assert_eq!(table["elements"][0]["title"], json!("Search"));
    assert_eq!(table["elements"][1]["enabled"], json!(false));
    assert!(c.capture_once().unwrap());
    brain.expect("media");
    brain.expect("media.frame.meta");
    assert_eq!(brain.expect("ax.elements")["unchanged"], json!(true));

    let el = |n| json!({"table": "t1", "n": n});
    let r = command(
        &mut brain,
        &mut c,
        json!([
            {"cmd_id": "c1", "line": "press #1", "frame_seq": 2, "mode": "background", "element": el(1)},
            {"cmd_id": "c2", "line": "type #1 \"Jev\"", "frame_seq": 2, "mode": "background", "element": el(1)},
            {"cmd_id": "c3", "line": "press #2", "frame_seq": 2, "mode": "background", "element": el(2)},
            {"cmd_id": "c4", "line": "press #1", "frame_seq": 2, "mode": "background", "element": {"table": "t9", "n": 1}},
            {"cmd_id": "c5", "line": "click 10 10", "frame_seq": 2, "mode": "background"},
        ]),
    );
    assert_eq!(r[0]["observed"]["via"], json!("ax-press"));
    assert_eq!(r[1]["observed"]["via"], json!("ax-insert"));
    assert_eq!(r[2]["error"], json!("element_disabled"));
    assert_eq!(r[3]["error"], json!("stale_target"));
    assert_eq!(r[4]["observed"]["via"], json!("pid-events"));
    assert_eq!(h.acted.borrow().len(), 2);
    assert!(h.posted.borrow().iter().all(|(m, _)| *m == Mode::Background));

    // The element moved: the old table no longer holds.
    h.tree.borrow_mut()[0].rect = [10, 10, 80, 30];
    let r = command(
        &mut brain,
        &mut c,
        json!([{"cmd_id": "c6", "line": "press #1", "frame_seq": 2, "mode": "background", "element": el(1)}]),
    );
    assert_eq!(r[0]["error"], json!("stale_target"));
    // Queries answer with the target's elements only.
    brain.say("ax.query", json!({"query_id": "q1"}));
    c.pump(T).unwrap();
    let res = brain.expect("ax.result");
    assert_eq!(res["app"], json!("FixtureApp"));
    assert_eq!(res["elements"].as_array().unwrap().len(), 2);
    assert!(h.ax_reads.borrow().iter().all(|b| *b == APP));
}

#[test]
fn background_refuses_focus_stealing_element_lines_and_says_why() {
    // #747: in Background mode a focus line, or a press on a text field (which
    // focuses it), would pull the target to the front. The client refuses it
    // before the backend is called, and the refusal goes back to the brain as
    // a failed result with a reason, never dropped.
    let (mut c, mut brain, h) = session(Mode::Background, true);
    let field = AxNode {
        role: "field".into(),
        title: Some("Name".into()),
        enabled: true,
        owner: Some(APP),
        rect: [300, 400, 200, 30],
        ..Default::default()
    };
    h.tree
        .borrow_mut()
        .extend([button("Search", [600, 300, 80, 30], true), field]);
    assert!(c.capture_once().unwrap());
    brain.expect("media");
    brain.expect("media.frame.meta");
    let table = brain.expect("ax.elements");
    assert_eq!(table["elements"][0]["title"], json!("Search"));
    assert_eq!(table["elements"][1]["role"], json!("field"));

    let el = |n| json!({"table": "t1", "n": n});
    let r = command(
        &mut brain,
        &mut c,
        json!([
            {"cmd_id": "c1", "line": "focus #1", "frame_seq": 1, "mode": "background", "element": el(1)},
            {"cmd_id": "c2", "line": "press #2", "frame_seq": 1, "mode": "background", "element": el(2)},
            {"cmd_id": "c3", "line": "focus #2", "frame_seq": 1, "mode": "background", "element": el(2)},
            {"cmd_id": "c4", "line": "press #1", "frame_seq": 1, "mode": "background", "element": el(1)},
            {"cmd_id": "c5", "line": "type #2 \"Ada\"", "frame_seq": 1, "mode": "background", "element": el(2)},
        ]),
    );
    assert_eq!(r.len(), 5, "every line gets a result: {r:?}");
    for (i, id) in ["c1", "c2", "c3"].iter().enumerate() {
        assert_eq!(r[i]["cmd_id"], json!(id));
        assert_eq!(r[i]["ok"], json!(false), "{id} is refused: {}", r[i]);
        let why = r[i]["error"].as_str().expect("a refusal carries its reason");
        assert!(why.starts_with("background_focus: "), "{why}");
        assert!(why.contains("Drive mode"), "the reason says what to do instead: {why}");
    }
    // Pressing a button and typing into a field still run in Background.
    assert_eq!(r[3]["observed"]["via"], json!("ax-press"));
    assert_eq!(r[4]["observed"]["via"], json!("ax-insert"));
    let acted = h.acted.borrow();
    assert_eq!(acted.len(), 2, "the refused lines never reached the backend: {acted:?}");
    assert!(acted.iter().all(|(_, a)| *a != AxAction::Focus));
}

#[test]
fn private_capture_stops_for_good_when_the_pid_is_reused() {
    let (mut c, mut brain, h) = session(Mode::DryRun, true);
    assert!(c.capture_once().unwrap());
    while !brain.idle() {}
    h.alive.borrow_mut().insert(APP.pid, 999); // same pid, another process
    assert!(!c.capture_once().unwrap());
    h.alive.borrow_mut().insert(APP.pid, APP.start_time);
    assert!(!c.capture_once().unwrap(), "latched");
    assert!(brain.idle(), "nothing sent after the guard tripped");
    assert_eq!(*h.grabs.borrow(), 2);
    assert!(c.log.iter().any(|l| l.contains("pid was reused")));
}

#[test]
fn escape_twice_nacks_and_stops_every_later_command() {
    let (mut c, mut brain, h) = session(Mode::Background, true);
    c.capture_once().unwrap();
    while !brain.idle() {}
    let esc = |t| UserEvent {
        kind: UserEventKind::KeyDown { escape: true },
        tag: 0,
        t,
    };
    assert_eq!(c.on_user_event(esc(1.0)).unwrap(), Decision::Ignore);
    assert_eq!(c.on_user_event(esc(1.4)).unwrap(), Decision::KillAll);
    assert_eq!(
        brain.expect("computer.input.nack"),
        json!({"scope": "escape", "cmd_ids": [], "released": []})
    );
    assert!(c.stopped());
    let r = command(
        &mut brain,
        &mut c,
        json!([{"cmd_id": "c1", "line": "click 10 10", "frame_seq": 1, "mode": "background"}]),
    );
    assert_eq!(r[0]["ok"], json!(false));
    assert!(h.posted.borrow().is_empty());
    assert!(!c.capture_once().unwrap());
}

#[test]
fn guide_mode_refuses_every_acting_command_and_posts_nothing() {
    let (mut c, mut brain, h) = session(Mode::Guide, true);
    h.tree.borrow_mut().push(button("Search", [600, 300, 80, 30], true));
    assert!(c.capture_once().unwrap());
    while !brain.idle() {}
    let el = json!({"table": "t1", "n": 1});
    // A brain (buggy or compromised) sending acting lines in guide: every one refused here.
    let r = command(
        &mut brain,
        &mut c,
        json!([
            {"cmd_id": "c1", "line": "click 10 10", "frame_seq": 1, "mode": "guide"},
            {"cmd_id": "c2", "line": "press return", "frame_seq": 1},
            {"cmd_id": "c3", "line": "type \"hi\"", "frame_seq": 1, "mode": "guide"},
            {"cmd_id": "c4", "line": "press #1", "frame_seq": 1, "mode": "guide", "element": el},
            {"cmd_id": "c5", "line": "focus #1", "frame_seq": 1, "mode": "guide", "element": el},
            {"cmd_id": "c6", "line": "scroll 10 10 0 3", "frame_seq": 1, "mode": "guide"},
            {"cmd_id": "c7", "line": "say \"It is the blue button\"", "frame_seq": 1, "mode": "guide"},
        ]),
    );
    for res in &r[..6] {
        assert_eq!(res["ok"], json!(false), "{res}");
        assert_eq!(res["error"], json!("bad_command: guide mode never acts"), "{res}");
    }
    assert_eq!(r[6]["observed"]["via"], json!("noop"), "say is not input");
    assert!(h.posted.borrow().is_empty(), "nothing posted in guide");
    assert!(h.acted.borrow().is_empty(), "no accessibility action in guide");
}

#[test]
fn windows_private_session_announces_the_selected_display_before_the_first_frame() {
    use voxis_client_core::backend::{Capture, Frame};
    use voxis_client_core::privacy::{CapturePlan, WindowInfo};

    struct Screens(fakes::FakeCapture);

    impl Capture for Screens {
        fn displays(&self) -> Vec<DisplayInfo> {
            let screen = |id, origin| DisplayInfo {
                id,
                origin,
                ..self.0.display.clone()
            };
            vec![
                screen(1, [0.0, 0.0]),
                screen(3, [1280.0, 0.0]),
                screen(7, [-1280.0, -200.0]),
            ]
        }
        fn display_bounds(&self, display: u32) -> Option<[f64; 4]> {
            let d = self.displays().into_iter().find(|d| d.id == display)?;
            Some([d.origin[0], d.origin[1], d.width_pt, d.height_pt])
        }
        fn windows(&self) -> Vec<WindowInfo> {
            vec![WindowInfo {
                owner: APP,
                rect: [-1280.0, -200.0, 1280.0, 800.0],
                on_screen: true,
            }]
        }
        fn grab(&mut self, display: u32, plan: &CapturePlan) -> Result<Frame, String> {
            self.0.grab(display, plan)
        }
    }

    let (client_end, brain_end) = mem_pair();
    let mut brain = Brain(brain_end);
    brain.say("session.created", json!({"session": "s_1", "brain": "test"}));
    let (mut backends, h) = fakes::backends(Some(APP));
    backends.capture = Box::new(Screens(fakes::FakeCapture {
        owner: Some(APP),
        ..Default::default()
    }));
    let mut cfg = ClientConfig::new("voxis-windows/0.1");
    cfg.scope = CaptureScope::Private {
        display: 7,
        binding: APP,
        name: "FixtureApp".into(),
    };
    let mut c = Client::new(cfg, client_end, backends);
    c.start(T).unwrap();
    let create: SessionCreate = serde_json::from_value(brain.expect("session.create")).unwrap();
    assert_eq!(create.displays.iter().map(|d| d.id).collect::<Vec<_>>(), [7, 1, 3]);
    assert!(c.capture_once().unwrap());
    brain.expect("media");
    let meta = brain.expect("media.frame.meta");
    assert_eq!(meta["display"], 7);
    assert_eq!(meta["region"], json!([-1280.0, -200.0, 1280.0, 800.0]));
    brain.expect("ax.elements");
    let r = command(
        &mut brain,
        &mut c,
        json!([{"cmd_id": "p", "line": "click 10 10", "frame_seq": 1, "mode": "dry-run"}]),
    );
    assert_eq!(r[0]["observed"]["planned"][0], "mouse_move -1269.5 -189.5");
    assert!(h.posted.borrow().is_empty());
}

#[test]
fn each_capture_cycle_reads_the_live_display_layout() {
    // Public #748: a monitor moved after startup. The session refreshes the
    // layout before it reads bounds, so the frame's region follows the
    // monitor instead of the startup coordinates (Private mode found no
    // target window there before).
    use std::cell::Cell;
    use std::rc::Rc;
    use voxis_client_core::backend::{Capture, Frame};
    use voxis_client_core::privacy::{CapturePlan, WindowInfo};

    struct Moving {
        inner: fakes::FakeCapture,
        /// Where the OS has the monitor now; `live` catches up on refresh.
        os: Rc<Cell<[f64; 2]>>,
        live: [f64; 2],
    }

    impl Capture for Moving {
        fn refresh(&mut self) {
            self.live = self.os.get();
        }
        fn displays(&self) -> Vec<DisplayInfo> {
            vec![DisplayInfo {
                origin: self.live,
                ..self.inner.display.clone()
            }]
        }
        fn display_bounds(&self, _display: u32) -> Option<[f64; 4]> {
            let d = &self.inner.display;
            Some([self.live[0], self.live[1], d.width_pt, d.height_pt])
        }
        fn windows(&self) -> Vec<WindowInfo> {
            // Windows are always read live, as on Windows.
            let o = self.os.get();
            vec![WindowInfo {
                owner: APP,
                rect: [o[0] + 10.0, o[1] + 10.0, 400.0, 300.0],
                on_screen: true,
            }]
        }
        fn grab(&mut self, display: u32, plan: &CapturePlan) -> Result<Frame, String> {
            self.inner.grab(display, plan)
        }
    }

    let os = Rc::new(Cell::new([0.0, 0.0]));
    let (client_end, brain_end) = mem_pair();
    let mut brain = Brain(brain_end);
    brain.say("session.created", json!({"session": "s_1", "brain": "test"}));
    let (mut backends, _h) = fakes::backends(Some(APP));
    backends.capture = Box::new(Moving {
        inner: fakes::FakeCapture {
            owner: Some(APP),
            ..Default::default()
        },
        os: os.clone(),
        live: [0.0, 0.0],
    });
    let mut cfg = ClientConfig::new("voxis-windows/0.1");
    cfg.scope = CaptureScope::Private {
        display: 1,
        binding: APP,
        name: "FixtureApp".into(),
    };
    let mut c = Client::new(cfg, client_end, backends);
    c.start(T).unwrap();
    brain.expect("session.create");
    assert!(c.capture_once().unwrap());
    brain.expect("media");
    assert_eq!(
        brain.expect("media.frame.meta")["region"],
        json!([2.0, 2.0, 416.0, 316.0])
    );
    brain.expect("ax.elements");

    // The user moves the monitor 1280 points right and 200 down. The
    // window keeps its place on it; the region (8 points of padding)
    // follows.
    os.set([1280.0, 200.0]);
    assert!(c.capture_once().unwrap());
    brain.expect("media");
    assert_eq!(
        brain.expect("media.frame.meta")["region"],
        json!([1282.0, 202.0, 416.0, 316.0])
    );
}

#[test]
fn session_create_carries_the_platform() {
    let (client_end, brain_end) = mem_pair();
    let mut brain = Brain(brain_end);
    brain.say("session.created", json!({"session": "s_1", "brain": "voxis/0.2"}));
    let mut c = Client::new(
        ClientConfig::new("voxis-windows/0.1"),
        client_end,
        fakes::backends(None).0,
    );
    c.start(Duration::from_secs(1)).unwrap();
    assert_eq!(brain.expect("session.create")["platform"], json!("windows"));
    let (_, mut brain2) = {
        let (client_end, brain_end) = mem_pair();
        let mut b = Brain(brain_end);
        b.say("session.created", json!({"session": "s_2", "brain": "voxis/0.2"}));
        let mut c = Client::new(ClientConfig::new("voxis-test/0.1"), client_end, fakes::backends(None).0);
        c.start(Duration::from_secs(1)).unwrap();
        (c, b)
    };
    assert_eq!(
        brain2.expect("session.create").get("platform"),
        None,
        "absent means macos"
    );
}

fn drive_session() -> (Client<MemTransport>, Brain, FakeHandles) {
    let (client_end, brain_end) = mem_pair();
    let (backends, handles) = fakes::backends(None);
    let mut cfg = ClientConfig::new("voxis-test/0.1");
    cfg.mode = Mode::Drive;
    cfg.drive_consent = true;
    let mut brain = Brain(brain_end);
    brain.say("session.created", json!({"session": "s_1", "brain": "voxis/0.2"}));
    let mut c = Client::new(cfg, client_end, backends);
    c.start(Duration::from_secs(1)).unwrap();
    brain.expect("session.create");
    assert!(c.capture_once().unwrap());
    while !brain.idle() {}
    (c, brain, handles)
}

fn cmd(id: &str, line: &str) -> Value {
    json!({"cmd_id": id, "line": line, "frame_seq": 1, "mode": "drive"})
}

/// A monitor that hands out one batch of user events per poll, in order.
fn monitor(polls: Vec<Vec<UserEvent>>) -> Box<dyn FnMut() -> Vec<UserEvent>> {
    let mut polls = polls.into_iter();
    Box::new(move || polls.next().unwrap_or_default())
}

const CLICK: UserEvent = UserEvent {
    kind: UserEventKind::MouseDown,
    tag: 0,
    t: 1.0,
};

fn esc(t: f64) -> UserEvent {
    UserEvent {
        kind: UserEventKind::KeyDown { escape: true },
        tag: 0,
        t,
    }
}

#[test]
fn escape_twice_releases_what_the_agent_holds() {
    let (mut c, mut brain, h) = drive_session();
    let r = command(
        &mut brain,
        &mut c,
        json!([cmd("c1", "hold control"), cmd("c2", "hold mouse")]),
    );
    assert!(r.iter().all(|r| r["ok"] == json!(true)), "{r:?}");
    assert_eq!(h.held.borrow().names(), ["control", "mouse_left"]);
    c.on_user_event(esc(1.0)).unwrap();
    // The first Esc while the agent holds keys is already a takeover: it lets go.
    let first = brain.expect("computer.input.nack");
    assert_eq!(first["scope"], json!("user-input"));
    assert_eq!(first["released"], json!(["control", "mouse_left"]));
    assert_eq!(c.on_user_event(esc(1.3)).unwrap(), Decision::KillAll);
    assert_eq!(brain.expect("computer.input.nack")["scope"], json!("escape"));
    assert!(h.held.borrow().is_empty());
    let posted = h.posted.borrow();
    let tail: Vec<String> = posted.iter().rev().take(2).map(|(_, e)| e.to_string()).collect();
    assert_eq!(
        tail,
        ["key_up control", "mouse_up left"],
        "button up, then the key, actually posted"
    );
}

#[test]
fn a_stop_mid_drag_lets_go_where_the_button_went_down() {
    // Esc twice, a takeover or exit while the agent drags: letting go over
    // whatever the pointer was dragged onto would fire it.
    let lines = ["move 10 72", "hold mouse", "move 640 360"];
    for stop in ["esc", "exit"] {
        let (mut c, mut brain, h) = drive_session();
        let batch: Vec<Value> = lines
            .iter()
            .enumerate()
            .map(|(i, l)| cmd(&format!("c{i}"), l))
            .collect();
        let r = command(&mut brain, &mut c, json!(batch));
        assert!(r.iter().all(|r| r["ok"] == json!(true)), "{r:?}");
        let down = h.posted.borrow()[0].1.to_string(); // the move before the button went down
        if stop == "esc" {
            c.on_user_event(esc(1.0)).unwrap();
        } else {
            drop(c);
        }
        let posted = h.posted.borrow();
        let tail: Vec<String> = posted.iter().rev().take(2).rev().map(|(_, e)| e.to_string()).collect();
        assert_eq!(tail, [down.as_str(), "mouse_up left"], "{stop}");
        assert!(h.held.borrow().is_empty());
    }
    // The brain's own `release all` ends the drag where the pointer is.
    let (mut c, mut brain, h) = drive_session();
    let mut batch: Vec<Value> = lines
        .iter()
        .enumerate()
        .map(|(i, l)| cmd(&format!("c{i}"), l))
        .collect();
    batch.push(cmd("c9", "release all"));
    command(&mut brain, &mut c, json!(batch));
    let posted: Vec<String> = h.posted.borrow().iter().map(|(_, e)| e.to_string()).collect();
    assert_eq!(posted.len(), 4, "{posted:?}"); // no move back
    assert_eq!(posted[3], "mouse_up left");
}

#[test]
fn takeover_fires_while_a_batch_runs_and_the_rest_never_runs() {
    let (mut c, mut brain, h) = drive_session();
    // Nothing before c1; the user clicks before c2.
    c.set_user_monitor(monitor(vec![vec![], vec![CLICK]]));
    brain.say(
        "computer.commands",
        json!({"cmds": [cmd("c1", "hold shift"), cmd("c2", "press a"), cmd("c3", "press b")]}),
    );
    c.pump(T).unwrap();
    let nack = brain.expect("computer.input.nack");
    assert_eq!(
        nack,
        json!({"scope": "user-input", "cmd_ids": ["c2", "c3"], "released": ["shift"]})
    );
    let results = brain.expect("computer.command.results")["results"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(results[0]["ok"], json!(true));
    for r in &results[1..] {
        assert_eq!(r["error"], json!("bad_command: interrupted by the user"));
    }
    let keys: Vec<String> = h.posted.borrow().iter().map(|(_, e)| e.to_string()).collect();
    assert_eq!(
        keys,
        ["key_down shift", "key_up shift"],
        "c2 and c3 never posted, shift let go"
    );
}

#[test]
fn escape_twice_mid_batch_stops_before_the_next_command_in_any_mode() {
    // Background: takeover is off, Esc twice still stops the batch at once.
    let (mut c, mut brain, h) = session(Mode::Background, true);
    c.capture_once().unwrap();
    while !brain.idle() {}
    c.set_user_monitor(monitor(vec![vec![], vec![esc(1.0), esc(1.2)]]));
    let bg = |id: &str, n: u32| json!({"cmd_id": id, "line": format!("click {n} {n}"), "frame_seq": 1, "mode": "background"});
    brain.say(
        "computer.commands",
        json!({"cmds": [bg("c1", 10), bg("c2", 20), bg("c3", 30)]}),
    );
    c.pump(T).unwrap();
    assert_eq!(
        brain.expect("computer.input.nack"),
        json!({"scope": "escape", "cmd_ids": ["c2", "c3"], "released": []})
    );
    let results = brain.expect("computer.command.results")["results"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(
        results.iter().map(|r| r["ok"].as_bool().unwrap()).collect::<Vec<_>>(),
        [true, false, false]
    );
    assert!(c.stopped());
    assert_eq!(h.posted.borrow().len(), 3, "only c1's move, down and up");
    // Every later batch is refused.
    let r = command(&mut brain, &mut c, json!([bg("c4", 40)]));
    assert_eq!(r[0]["error"], json!("bad_command: stopped by the user"));
    assert_eq!(h.posted.borrow().len(), 3);
}

#[test]
fn the_runner_loop_sees_takeover_while_the_agent_holds_a_key() {
    // Between brain messages nothing is in flight; a held key still makes the agent busy.
    let (mut c, mut brain, h) = drive_session();
    command(&mut brain, &mut c, json!([cmd("c1", "hold control")]));
    c.set_user_monitor(monitor(vec![vec![CLICK]]));
    assert_eq!(c.poll_user().unwrap(), Decision::Interrupt);
    assert_eq!(brain.expect("computer.input.nack")["released"], json!(["control"]));
    assert!(h.held.borrow().is_empty());
    // Nothing held, nothing in flight: a click is the user's own business.
    c.set_user_monitor(monitor(vec![vec![CLICK]]));
    assert_eq!(c.poll_user().unwrap(), Decision::Ignore);
}

#[test]
fn background_mode_never_takes_over_but_esc_twice_still_stops() {
    let (mut c, mut brain, h) = session(Mode::Background, true);
    c.capture_once().unwrap();
    while !brain.idle() {}
    c.set_user_monitor(monitor(vec![vec![], vec![CLICK], vec![CLICK]]));
    let bg = |id: &str, line: &str| json!({"cmd_id": id, "line": line, "frame_seq": 1, "mode": "background"});
    let r = command(
        &mut brain,
        &mut c,
        json!([bg("c1", "click 10 10"), bg("c2", "click 20 20")]),
    );
    assert!(
        r.iter().all(|r| r["ok"] == json!(true)),
        "the user keeps working elsewhere: {r:?}"
    );
    assert_eq!(h.posted.borrow().len(), 6);
    c.set_user_monitor(monitor(vec![vec![esc(2.0), esc(2.2)]]));
    assert_eq!(c.poll_user().unwrap(), Decision::KillAll);
    assert!(c.stopped());
}

#[test]
fn a_failed_post_releases_and_so_do_release_all_and_exit() {
    let (mut c, mut brain, h) = drive_session();
    // Windows cuts the post short after the first event of `press control+c`.
    *h.fail_after.borrow_mut() = Some(1);
    let r = command(&mut brain, &mut c, json!([cmd("c1", "press control+c")]));
    assert_eq!(r[0]["ok"], json!(false));
    assert!(h.held.borrow().is_empty(), "control was let go");
    assert!(
        h.released.borrow().contains(&vec!["control".to_string()]),
        "{:?}",
        h.released.borrow()
    );
    assert_eq!(h.posted.borrow().last().unwrap().1.to_string(), "key_up control");
    // `release all` lets go of everything.
    command(&mut brain, &mut c, json!([cmd("c2", "hold shift")]));
    let r = command(&mut brain, &mut c, json!([cmd("c3", "release all")]));
    assert_eq!(r[0]["observed"]["released"], json!(["shift"]));
    // Exit (or an error unwinding the client) lets go too.
    command(&mut brain, &mut c, json!([cmd("c4", "hold option")]));
    drop(c);
    assert_eq!(h.released.borrow().last().unwrap(), &vec!["option".to_string()]);
    assert!(h.held.borrow().is_empty());
}

#[test]
fn open_is_planned_in_dry_run_and_never_leaves_the_target() {
    let open = |id: &str, name: &str, mode: &str| json!([{"cmd_id": id, "line": format!("open \"{name}\""), "frame_seq": 1, "mode": mode}]);
    let (mut c, mut brain, _) = session(Mode::DryRun, false);
    let r = command(&mut brain, &mut c, open("o1", "Notepad", "dry-run"));
    assert_eq!(r[0]["observed"], json!({"via": "dry-run", "planned": ["open"]}));
    let (mut c, mut brain, h) = session(Mode::Background, true);
    let r = command(&mut brain, &mut c, open("o2", "Notepad", "background"));
    assert_eq!(r[0]["error"], json!("off_target_app"));
    let r = command(&mut brain, &mut c, open("o3", "fixtureapp.exe", "background"));
    assert_eq!(r[0]["ok"], json!(true));
    assert_eq!(r[0]["observed"], json!({"via": "workspace"}));
    assert_eq!(
        *h.opened.borrow(),
        vec![(
            "fixtureapp.exe".to_string(),
            Mode::Background,
            Some("FixtureApp".to_string())
        )]
    );
    // HTTPS links work even with a Private target; mailto and dangerous schemes are rejected.
    let r = command(&mut brain, &mut c, open("o4", "https://example.com/docs", "background"));
    assert_eq!(r[0]["ok"], json!(true));
    let r = command(&mut brain, &mut c, open("o5", "mailto:help@example.com", "background"));
    assert_eq!(r[0]["error"], json!("off_target_app"));
    let r = command(&mut brain, &mut c, open("o6", "javascript:alert(1)", "background"));
    assert!(r[0]["error"].as_str().unwrap().starts_with("open_scheme_refused"));
    assert!(h.posted.borrow().is_empty());

    // Without a ShellBackend (NoopShell), open falls back cleanly with bad_command.
    let (client_end, brain_end) = mem_pair();
    let (mut backends, _) = fakes::backends(Some(APP));
    backends.shell = Box::new(voxis_client_core::backend::NoopShell);
    let mut cfg = ClientConfig::new("voxis-test/0.1");
    cfg.mode = Mode::Background;
    cfg.scope = CaptureScope::Private {
        display: 1,
        binding: APP,
        name: "FixtureApp".into(),
    };
    let mut brain = Brain(brain_end);
    brain.say("session.created", json!({"session": "s_1", "brain": "voxis/0.2"}));
    let mut c = Client::new(cfg, client_end, backends);
    c.start(Duration::from_secs(1)).unwrap();
    let _ = brain.expect("session.create");
    let r = command(&mut brain, &mut c, open("o7", "fixtureapp.exe", "background"));
    assert_eq!(
        r[0]["error"],
        json!("bad_command: this client cannot open apps or folders yet")
    );
}

#[test]
fn client_state_never_names_another_app() {
    let (mut c, mut brain, _) = session(Mode::DryRun, true);
    let other = TargetBinding { pid: 7, start_time: 7 };
    c.send_state(vec![], Point { x: 1.0, y: 2.0 }, Some(other)).unwrap();
    assert_eq!(brain.expect("client.state")["frontmost_app"], Value::Null);
    c.send_state(vec![], Point { x: 1.0, y: 2.0 }, Some(APP)).unwrap();
    assert_eq!(brain.expect("client.state")["frontmost_app"], json!("FixtureApp"));
}

#[test]
fn a_wait_holds_back_later_commands_and_the_session_stays_responsive() {
    let (mut c, mut brain, _) = session(Mode::DryRun, false);
    let ids = |v: Value| -> Vec<Value> {
        let results = v["results"].as_array().unwrap();
        results.iter().map(|r| r["cmd_id"].clone()).collect()
    };
    let start = Instant::now();
    let line = |id: &str, line: &str| json!({"cmd_id": id, "line": line});
    brain.say(
        "computer.commands",
        json!({"cmds": [line("c1", "say \"a\""), line("c2", "wait 150"), line("c3", "say \"b\"")]}),
    );
    c.pump(T).unwrap();
    assert_eq!(ids(brain.expect("computer.command.results")), ["c1"]);
    // Frames, queries and more commands are handled while it waits.
    assert!(c.capture_once().unwrap());
    brain.expect("media");
    brain.expect("media.frame.meta");
    brain.say("ax.query", json!({"query_id": "q1"}));
    c.pump(T).unwrap();
    brain.expect("ax.result");
    brain.say("computer.commands", json!({"cmds": [line("c4", "say \"c\"")]}));
    c.pump(T).unwrap();
    assert!(brain.idle(), "c4 keeps its place in the queue");
    while c.results.len() < 4 {
        c.pump(Duration::from_secs(5)).unwrap(); // returns when the wait is over, not after 5 s
    }
    let took = start.elapsed();
    assert!(
        took >= Duration::from_millis(150) && took < Duration::from_secs(3),
        "{took:?}"
    );
    assert_eq!(ids(brain.expect("computer.command.results")), ["c2", "c3", "c4"]);
}

#[test]
fn stop_cuts_a_wait_short_and_drops_what_follows() {
    let batch = json!({"cmds": [cmd("c1", "hold shift"), cmd("c2", "wait 60"), cmd("c3", "press a")]});
    let (mut c, mut brain, h) = drive_session();
    brain.say("computer.commands", batch.clone());
    c.pump(T).unwrap();
    brain.expect("computer.command.results");
    assert_eq!(c.on_user_event(CLICK).unwrap(), Decision::Interrupt);
    assert_eq!(
        brain.expect("computer.input.nack"),
        json!({"scope": "user-input", "cmd_ids": ["c2", "c3"], "released": ["shift"]})
    );
    let refused = brain.expect("computer.command.results")["results"].clone();
    assert_eq!(refused[1]["error"], json!("bad_command: interrupted by the user"));

    // The brain ends the task: nothing is sent back, and Shift comes up.
    let batch2 = json!({"cmds": [cmd("c4", "hold shift"), cmd("c5", "wait 60"), cmd("c6", "press a")]});
    brain.say("computer.commands", batch2);
    c.pump(T).unwrap();
    brain.expect("computer.command.results");
    brain.say("computer.label.updated", json!({"label": "Paused"}));
    std::thread::sleep(Duration::from_millis(80)); // the wait is over too, but the task ended first
    c.pump(T).unwrap();
    c.pump(Duration::ZERO).unwrap();
    assert!(brain.idle());
    let posted: Vec<String> = h.posted.borrow().iter().map(|(_, e)| e.to_string()).collect();
    let once = ["key_down shift", "key_up shift"];
    assert_eq!(posted, [once, once].concat(), "never `press a`");
}

/// Accept a move between refusals. Leave input classification to the session.
struct OffTargetInput {
    inner: Box<dyn Input>,
    error: &'static str,
}

impl Input for OffTargetInput {
    fn name(&self) -> &'static str {
        self.inner.name()
    }

    fn post(
        &mut self,
        events: &[PlannedEvent],
        mode: Mode,
        target: Option<TargetBinding>,
    ) -> Result<&'static str, String> {
        if matches!(events, [PlannedEvent::MouseMove { .. }]) {
            self.inner.post(events, mode, target)
        } else {
            Err(self.error.into())
        }
    }

    fn release_all(&mut self) -> Result<Vec<String>, String> {
        self.inner.release_all()
    }
}

fn off_target_session(client: &str, mode: Mode, error: &'static str) -> (Client<MemTransport>, Brain, FakeHandles) {
    let (client_end, brain_end) = mem_pair();
    let (mut backends, h) = fakes::backends(Some(APP));
    backends.input = Box::new(OffTargetInput {
        inner: backends.input,
        error,
    });
    let mut cfg = ClientConfig::new(client);
    cfg.mode = mode;
    cfg.drive_consent = mode == Mode::Drive;
    cfg.scope = CaptureScope::Private {
        display: 1,
        binding: APP,
        name: "FixtureApp".into(),
    };
    let mut brain = Brain(brain_end);
    brain.say("session.created", json!({"session": "s_1", "brain": "voxis/0.2"}));
    let mut c = Client::new(cfg, client_end, backends);
    c.start(T).unwrap();
    brain.expect("session.create");
    assert!(c.capture_once().unwrap());
    while !brain.idle() {}
    (c, brain, h)
}

#[test]
fn background_off_target_window_refusals_get_distinct_local_hints() {
    let (mut c, mut brain, h) = off_target_session("voxis-windows/0.1", Mode::Background, "off_target_window");
    let bg = |id: &str, line: &str| json!({"cmd_id": id, "line": line, "frame_seq": 1, "mode": "background"});
    let r = command(
        &mut brain,
        &mut c,
        json!([
            bg("p1", "click 10 20"),
            bg("ok", "move 30 40"),
            bg("k1", r#"type "search words""#),
            bg("k2", "press return"),
            bg("p2", "scroll 20 30 0 1"),
        ]),
    );
    assert_eq!(r.len(), 5);
    for (res, id) in r.iter().zip(["p1", "ok", "k1", "k2", "p2"]) {
        assert_eq!(res["cmd_id"], id);
        assert_eq!(res["ok"], id == "ok");
        if id == "ok" {
            assert_eq!(res["observed"]["via"], "pid-events");
        } else {
            assert_eq!(res["error"], "off_target_window");
            assert!(res.get("observed").is_none());
        }
    }
    let pointer = "Background pointer input refused. Check that the requested point is inside the target window and unobstructed.";
    let keyboard = "Background keyboard/text input refused. Check that the target window is still open and the intended field is selected.";
    assert_eq!(
        c.refusal_hints().collect::<Vec<_>>(),
        [
            format!("p1: {pointer}"),
            format!("k1: {keyboard}"),
            format!("k2: {keyboard}"),
            format!("p2: {pointer}")
        ]
    );
    assert!(c.log.is_empty() && c.said.is_empty());
    assert_eq!(h.posted.borrow().len(), 1);
    assert_eq!(h.released.borrow().len(), 4);
}

#[test]
fn off_target_window_hints_stay_gated_to_exact_windows_background_post_failures() {
    let windows = "voxis-windows/0.1";
    for (client, mode, error) in [
        ("voxis-linux/0.1", Mode::Background, "off_target_window"),
        (windows, Mode::Drive, "off_target_window"),
        (
            windows,
            Mode::Background,
            "off_target_window: the target app is not in front",
        ),
        (windows, Mode::Background, "input: blocked part way (fake)"),
    ] {
        let (mut c, mut brain, _) = off_target_session(client, mode, error);
        let r = command(
            &mut brain,
            &mut c,
            json!([{"cmd_id": "c1", "line": "click 10 10", "frame_seq": 1}]),
        );
        assert_eq!(r[0]["error"], error);
        assert!(c.refusal_hints().next().is_none());
    }

    let (mut c, mut brain, _) = off_target_session(windows, Mode::Background, "off_target_window");
    let r = command(
        &mut brain,
        &mut c,
        json!([
            {"cmd_id": "c1", "line": "click 10 10", "frame_seq": 99},
            {"cmd_id": "c2", "line": "press #1", "frame_seq": 1, "element": {"table": "t9", "n": 1}},
        ]),
    );
    assert_eq!(r[0]["error"], "no_frame_mapping");
    assert_eq!(r[1]["error"], "stale_target");
    assert!(c.refusal_hints().next().is_none());

    c.cfg.scope = CaptureScope::FullScreen { display: 1 };
    let r = command(
        &mut brain,
        &mut c,
        json!([{"cmd_id": "c3", "line": "press return", "frame_seq": 1}]),
    );
    assert_eq!(r[0]["error"], "no_target_app");
    assert!(c.refusal_hints().next().is_none());
}

#[test]
fn seen_cmds_deduplicates_and_resets_on_new_session() {
    let (mut c, mut brain, h) = session(Mode::DryRun, false);
    let r1 = command(
        &mut brain,
        &mut c,
        json!([{"cmd_id": "dup_1", "line": "label 10 20 \"first\""}]),
    );
    assert_eq!(r1.len(), 1);
    assert_eq!(h.drawn_history.borrow().len(), 1);

    // Re-delivering the same cmd_id within the 512-entry window is ignored without emitting results.
    brain.say(
        "computer.commands",
        json!({"cmds": [{"cmd_id": "dup_1", "line": "label 10 20 \"second\""}]}),
    );
    c.pump(T).unwrap();
    assert!(brain.idle());
    assert_eq!(h.drawn_history.borrow().len(), 1);
    assert!(
        c.log
            .iter()
            .any(|l| l.contains("dup_1") && l.contains("delivered again"))
    );

    // Pushing 512 distinct ids evicts `dup_1`, so it can run again afterwards.
    let batch: Vec<Value> = (0..512)
        .map(|i| json!({"cmd_id": format!("fill_{i}"), "line": "wait 0"}))
        .collect();
    let r_fill = command(&mut brain, &mut c, Value::Array(batch));
    assert_eq!(r_fill.len(), 512);
    let r2 = command(
        &mut brain,
        &mut c,
        json!([{"cmd_id": "dup_1", "line": "label 10 20 \"evicted\""}]),
    );
    assert_eq!(r2.len(), 1);
    assert_eq!(h.drawn_history.borrow().len(), 2);

    // `session.created` clears `seen_cmds`.
    let _ = command(&mut brain, &mut c, json!([{"cmd_id": "reset_id", "line": "wait 0"}]));
    brain.say("session.created", json!({"session": "s_2", "brain": "voxis/0.2"}));
    c.pump(T).unwrap();
    let r3 = command(
        &mut brain,
        &mut c,
        json!([{"cmd_id": "reset_id", "line": "label 10 20 \"after reset\""}]),
    );
    assert_eq!(r3.len(), 1);
    assert_eq!(h.drawn_history.borrow().len(), 3);
}

#[test]
fn ax_only_refuses_on_focus_failure_or_off_target_frontmost_app() {
    let (mut c, mut brain, h) = session(Mode::Background, true);
    *h.tree.borrow_mut() = vec![AxNode {
        role: "window".into(),
        title: Some("Win".into()),
        enabled: true,
        owner: Some(APP),
        rect: [0, 0, 800, 600],
        children: vec![button("Save", [20, 20, 60, 24], true)],
        ..Default::default()
    }];
    assert!(c.capture_once().unwrap());
    let _ = brain.expect("media");
    let _ = brain.expect("media.frame.meta");
    let _ = brain.expect("ax.elements");

    *h.fail_ax_focus.borrow_mut() = true;
    let r = command(
        &mut brain,
        &mut c,
        json!([
            {"cmd_id": "c1", "line": "press #1", "frame_seq": 1, "element": {"table": "t1", "n": 1}, "ax_only": true},
            {"cmd_id": "c2", "line": "press #1", "frame_seq": 1, "element": {"table": "t1", "n": 1}, "ax_only": false}
        ]),
    );
    assert_eq!(r[0]["ok"], json!(false));
    assert!(r[0]["error"].as_str().unwrap().starts_with("ax_focus_failed"));
    assert_eq!(r[1]["ok"], json!(false));
    assert!(!r[1]["error"].as_str().unwrap().starts_with("ax_focus_failed"));
    *h.fail_ax_focus.borrow_mut() = false;
    let r_ok = command(
        &mut brain,
        &mut c,
        json!([{"cmd_id": "c3", "line": "press #1", "frame_seq": 1, "element": {"table": "t1", "n": 1}}]),
    );
    assert_eq!(r_ok[0]["ok"], json!(true));

    // In Drive mode with `ax_only`, a different frontmost app refuses before touching AX.
    let (client_end, brain_end) = mem_pair();
    let (backends, h_drive) = fakes::backends(Some(APP));
    *h_drive.tree.borrow_mut() = vec![button("Save", [20, 20, 60, 24], true)];
    *h_drive.frontmost.borrow_mut() = Some((9999, "OtherApp".into()));
    let mut cfg = ClientConfig::new("voxis-test/0.1");
    cfg.mode = Mode::Drive;
    cfg.drive_consent = true;
    cfg.scope = CaptureScope::Private {
        display: 1,
        binding: APP,
        name: "FixtureApp".into(),
    };
    let mut brain_d = Brain(brain_end);
    brain_d.say("session.created", json!({"session": "s_1", "brain": "voxis/0.2"}));
    let mut c_d = Client::new(cfg, client_end, backends);
    c_d.start(Duration::from_secs(1)).unwrap();
    let _ = brain_d.expect("session.create");
    assert!(c_d.capture_once().unwrap());
    let _ = brain_d.expect("media");
    let _ = brain_d.expect("media.frame.meta");
    let _ = brain_d.expect("ax.elements");
    let r = command(
        &mut brain_d,
        &mut c_d,
        json!([{"cmd_id": "d1", "line": "press #1", "frame_seq": 1, "element": {"table": "t1", "n": 1}, "ax_only": true}]),
    );
    assert!(r[0]["error"].as_str().unwrap().starts_with("ax_focus_failed"));
    assert!(h_drive.acted.borrow().is_empty());
}

#[test]
fn copy_command_writes_decoded_png_to_clipboard_and_validates_payload() {
    // 1x1 PNG encoded as standard base64 (`\x89PNG...`)
    let png_b64 = "iVBORw0KGgo=";
    let (mut c, mut brain, _) = session(Mode::DryRun, false);
    let r = command(
        &mut brain,
        &mut c,
        json!([{"cmd_id": "c1", "line": "copy 10 10 50 50", "image": {"png": png_b64, "width": 50, "height": 50}}]),
    );
    assert_eq!(r[0]["ok"], json!(true));
    assert_eq!(
        r[0]["observed"],
        json!({"via": "dry-run", "copied": "picture", "planned": ["copy"]})
    );

    let (mut c, mut brain, h) = session(Mode::Background, true);
    let r = command(
        &mut brain,
        &mut c,
        json!([
            {"cmd_id": "ok", "line": "copy 10 10 50 50", "image": {"png": png_b64}},
            {"cmd_id": "no_img", "line": "copy 10 10 50 50"},
            {"cmd_id": "not_png", "line": "copy 10 10 50 50", "image": {"png": "AAAA"}}
        ]),
    );
    assert_eq!(r[0]["ok"], json!(true));
    assert_eq!(r[0]["observed"], json!({"via": "clipboard", "copied": "picture"}));
    assert_eq!(h.copied_pngs.borrow().len(), 1);
    assert!(h.copied_pngs.borrow()[0].starts_with(&[0x89, 0x50, 0x4E, 0x47]));
    assert_eq!(r[1]["error"], json!("bad_command: copy came without a picture"));
    assert_eq!(r[2]["error"], json!("bad_command: copy came without a picture"));

    // Guide refuses clipboard mutation.
    let (mut c_g, mut brain_g, _) = session(Mode::Guide, false);
    let r_g = command(
        &mut brain_g,
        &mut c_g,
        json!([{"cmd_id": "g1", "line": "copy 1 1 16 16", "image": {"png": png_b64}}]),
    );
    assert_eq!(r_g[0]["error"], json!("bad_command: guide mode never acts"));
}

#[test]
fn draw_commands_run_in_guide_resolve_elements_enforce_limits_and_noop_when_disabled() {
    let (mut c, mut brain, h) = session(Mode::Guide, true);
    *h.tree.borrow_mut() = vec![button("Install", [40, 50, 80, 30], true)];
    assert!(c.capture_once().unwrap());
    let _ = brain.expect("media");
    let _ = brain.expect("media.frame.meta");
    let _ = brain.expect("ax.elements");

    let r = command(
        &mut brain,
        &mut c,
        json!([
            {"cmd_id": "d1", "line": "box 10 20 30 40 @b1 color=blue keep"},
            {"cmd_id": "d2", "line": "circle #1 color=#FF000080", "frame_seq": 1, "element": {"table": "t1", "n": 1}},
            {"cmd_id": "d3", "line": "answer 100 100 \"See [docs](https://example.com) and **done**\""}
        ]),
    );
    assert_eq!(r[0]["ok"], json!(true));
    assert_eq!(r[0]["observed"], json!({"via": "overlay"}));
    assert_eq!(r[1]["ok"], json!(true));
    assert_eq!(r[2]["ok"], json!(true));
    assert_eq!(h.drawn.borrow().len(), 3);
    assert_eq!(
        h.drawn.borrow()[1].1.as_ref().unwrap().title.as_deref(),
        Some("Install")
    );
    assert_eq!(h.drawn.borrow()[2].0.text.as_deref(), Some("See docs and **done**"));

    // Secure field and draw_paused refusals.
    *h.secure_rects.borrow_mut() = vec![[300, 300, 120, 30]];
    let r = command(
        &mut brain,
        &mut c,
        json!([{"cmd_id": "sec", "line": "box 310 305 40 20"}]),
    );
    assert!(r[0]["error"].as_str().unwrap().starts_with("draw_secure_field"));

    *h.draw_paused.borrow_mut() = true;
    let r = command(
        &mut brain,
        &mut c,
        json!([{"cmd_id": "paused", "line": "label 10 10 \"hi\""}]),
    );
    assert!(r[0]["error"].as_str().unwrap().starts_with("draw_paused"));
    *h.draw_paused.borrow_mut() = false;

    // Secret-asking text is rejected by parser before reaching overlay.
    let r = command(
        &mut brain,
        &mut c,
        json!([{"cmd_id": "ask_pw", "line": "card 10 10 \"Enter password\""}]),
    );
    assert!(r[0]["error"].as_str().unwrap().starts_with("bad_command:"));

    // Erase @b1, then keep-limit (8 kept max).
    let r = command(&mut brain, &mut c, json!([{"cmd_id": "e1", "line": "erase @b1"}]));
    assert_eq!(r[0]["ok"], json!(true));
    assert_eq!(h.drawn.borrow().len(), 2);

    // Clear resets board.
    let r = command(&mut brain, &mut c, json!([{"cmd_id": "clr", "line": "clear"}]));
    assert_eq!(r[0]["ok"], json!(true));
    assert!(h.drawn.borrow().is_empty());

    // When `draw_enabled = false`, legacy v1 lines return `noop` (`via: noop`) instead of failing.
    let (client_end, brain_end) = mem_pair();
    let (backends, h2) = fakes::backends(None);
    let mut cfg = ClientConfig::new("voxis-test/0.1");
    cfg.mode = Mode::Guide;
    cfg.draw_enabled = false;
    let mut b2 = Brain(brain_end);
    b2.say("session.created", json!({"session": "s_1", "brain": "voxis/0.2"}));
    let mut c2 = Client::new(cfg, client_end, backends);
    c2.start(Duration::from_secs(1)).unwrap();
    let create = b2.expect("session.create");
    assert!(!create["capabilities"].as_array().unwrap().contains(&json!("draw")));
    let r = command(
        &mut b2,
        &mut c2,
        json!([
            {"cmd_id": "v1_1", "line": "circle 10 20 30"},
            {"cmd_id": "v1_2", "line": "clear"}
        ]),
    );
    assert_eq!(r[0]["observed"], json!({"via": "noop"}));
    assert_eq!(r[1]["observed"], json!({"via": "noop"}));
    assert!(h2.drawn_history.borrow().is_empty());
}

#[test]
fn publish_state_masks_non_target_app_and_deduplicates_coarse_pointer() {
    let (mut c, mut brain, h) = session(Mode::DryRun, true);
    let other_pid = 9999;
    *h.frontmost.borrow_mut() = Some((other_pid, "PasswordManager".into()));
    *h.frontmost_bundle.borrow_mut() = Some("com.secret.vault".into());
    c.set_frames_held(Some("secure_field".into()));
    assert!(c.publish_state(Point { x: 12.0, y: 18.0 }, false).unwrap());
    let s1 = brain.expect("client.state");
    assert!(s1.get("frontmost_app").is_none() || s1["frontmost_app"].is_null());
    assert!(s1.get("frontmost_bundle").is_none() || s1["frontmost_bundle"].is_null());
    assert_eq!(s1["frames_held"], json!("secure_field"));

    // Coarse pointer unchanged -> no duplicate client.state sent.
    assert!(!c.publish_state(Point { x: 14.0, y: 19.0 }, false).unwrap());
    assert!(brain.idle());

    // Target app comes to front with AX focus -> name, bundle, ax_focus are sent.
    *h.frontmost.borrow_mut() = Some((APP.pid, "FixtureApp".into()));
    *h.frontmost_bundle.borrow_mut() = Some("com.fixture.app".into());
    *h.focused.borrow_mut() = Some(AxFocus {
        role: "button".into(),
        title: "Submit".into(),
        context: Some("Dialog".into()),
        after_cmd: None,
    });
    assert!(c.publish_state(Point { x: 14.0, y: 19.0 }, false).unwrap());
    let s2 = brain.expect("client.state");
    assert_eq!(s2["frontmost_app"], json!("FixtureApp"));
    assert_eq!(s2["frontmost_bundle"], json!("com.fixture.app"));
    assert_eq!(s2["ax_focus"]["title"], json!("Submit"));
}

#[test]
fn voice_out_live_memory_routines_answer_draw_event_and_task_actions() {
    let (client_end, brain_end) = mem_pair();
    let (backends, h) = fakes::backends(None);
    let mut cfg = ClientConfig::new("voxis-test/0.1");
    cfg.routines_enabled = true;
    cfg.live_enabled = true;
    cfg.voice_out = true;
    cfg.draw_enabled = true;
    cfg.confirm = ConfirmPolicy::Prompt;
    let mut brain = Brain(brain_end);
    brain.say(
        "session.created",
        json!({"session": "s_1", "brain": "voxis/1.0", "routines": true}),
    );
    let mut c = Client::new(cfg, client_end, backends);
    c.start(Duration::from_secs(1)).unwrap();
    let create = brain.expect("session.create");
    let caps = create["capabilities"].as_array().unwrap();
    assert!(
        !caps.contains(&json!("ax.query")),
        "FullScreen must not advertise ax.query: {caps:?}"
    );
    assert!(
        !caps.contains(&json!("ax.elements")),
        "FullScreen must not advertise ax.elements: {caps:?}"
    );
    for expected in ["draw", "draw.visible", "live", "voice.out", "routines"] {
        assert!(caps.contains(&json!(expected)), "missing {expected} in {caps:?}");
    }
    assert!(c.routines_supported);

    // Incoming Binary MediaKind::VoiceOut routes directly to AudioBackend::play_voice_pcm.
    let pcm = vec![10_u8, 20, 30, 40];
    brain
        .0
        .send_binary(media::encode(media::MediaKind::VoiceOut, 1.5, 7, &pcm))
        .unwrap();
    c.pump(T).unwrap();
    assert_eq!(*h.voice_out.borrow(), vec![pcm]);

    // Live start, incoming live.state/transcript/activity, audio chunks, live stop.
    c.start_live(Some("gemini-live"), true).unwrap();
    let ls = brain.expect("live.start");
    assert_eq!(ls["provider"], json!("gemini-live"));
    assert_eq!(ls["speak"], json!(true));
    assert!(*h.mic_active.borrow());
    h.mic_queue.borrow_mut().extend_from_slice(&[1, 2, 3, 4]);
    brain.say(
        "live.state",
        json!({"on": true, "provider": "gemini-live", "fps": 1.0, "audio_rate": 24000}),
    );
    c.pump(T).unwrap();
    c.poll_audio().unwrap();
    let (k, m) = brain.next();
    assert_eq!(k, "media");
    assert_eq!(m["kind"], json!(media::MediaKind::AudioIn as u8));

    brain.say(
        "live.transcript",
        json!({"role": "agent", "text": "Hi there", "final": true}),
    );
    brain.say(
        "live.activity",
        json!({"who": "user", "active": true, "interrupted": true}),
    );
    c.pump(T).unwrap();
    c.pump(T).unwrap();
    assert_eq!(c.live_transcripts.len(), 1);
    assert_eq!(*h.voice_flushes.borrow(), 1);
    c.stop_live().unwrap();
    let _ = brain.expect("live.stop");

    // Push-to-talk speech fallback on `error` (`code == "audio"`, `speech_fallback: true`).
    *h.fallback_transcript.borrow_mut() = Some("open reports".into());
    c.begin_talk().unwrap();
    c.send_audio_chunk(&[5, 6, 7, 8]).unwrap();
    let _ = brain.next(); // binary audio
    c.end_audio().unwrap();
    let _ = brain.expect("input.audio.end");
    brain.say(
        "error",
        json!({"code": "audio", "message": "stt down", "speech_fallback": true}),
    );
    c.pump(T).unwrap();
    let fallback_msg = brain.expect("input.text.append");
    assert_eq!(fallback_msg["text"], json!("open reports"));
    assert_eq!(fallback_msg["spoken"], json!(true));

    // Memory, routines, answer.insert, draw.event, task actions.
    c.set_memory("use keyboard shortcuts").unwrap();
    assert_eq!(brain.expect("memory.set")["text"], json!("use keyboard shortcuts"));
    c.set_routines(vec![Routine {
        name: "Daily".into(),
        plan: RoutinePlan {
            request: "open daily".into(),
            target: "Notes".into(),
            steps: vec![],
        },
    }])
    .unwrap();
    assert_eq!(brain.expect("routines.set")["routines"][0]["name"], json!("Daily"));
    assert!(c.insert_answer("  Copied\n\t\u{200B}summary  ").unwrap());
    assert_eq!(brain.expect("answer.insert")["text"], json!("Copied summary"));
    assert!(!c.insert_answer("   \u{200B}\r\n  ").unwrap());

    c.send_draw_event(DrawEvent {
        kind: DrawKind::Paused,
        ids: None,
        by: Some(DrawBy::User),
    })
    .unwrap();
    assert_eq!(brain.expect("draw.event")["kind"], json!("paused"));

    c.task_activate(TaskId::Int(5)).unwrap();
    assert_eq!(brain.expect("task.activate")["task_id"], json!(5));
    c.task_dismiss(TaskId::Int(5)).unwrap();
    assert_eq!(brain.expect("task.dismiss")["task_id"], json!(5));
    c.task_finish(TaskId::Str("t9".into())).unwrap();
    assert_eq!(brain.expect("task.finish")["task_id"], json!("t9"));

    // ConfirmPolicy::Prompt uses terminal prompter; overlay_confirm delegates asynchronously.
    c.set_confirm_prompter(Box::new(|r| r.summary.contains("Allow")));
    brain.say(
        "confirm.request",
        json!({"confirm_id": "cf_prompt", "summary": "Allow save", "countdown_s": 5.0}),
    );
    c.pump(T).unwrap();
    assert_eq!(
        brain.expect("confirm.reply"),
        json!({"confirm_id": "cf_prompt", "approved": true})
    );

    *h.overlay_confirm.borrow_mut() = true;
    brain.say(
        "confirm.request",
        json!({"confirm_id": "cf_ov", "summary": "Delete file", "countdown_s": 5.0}),
    );
    c.pump(T).unwrap();
    assert!(brain.idle());
    h.confirm_replies.borrow_mut().push(ConfirmReply {
        confirm_id: "cf_ov".into(),
        approved: false,
    });
    c.poll_overlay().unwrap();
    assert_eq!(
        brain.expect("confirm.reply"),
        json!({"confirm_id": "cf_ov", "approved": false})
    );
}

#[test]
fn drive_and_live_wait_for_ui_yield_ack_before_desktop_input() {
    let (client_end, brain_end) = mem_pair();
    let (backends, h) = fakes::backends(None);
    let mut cfg = ClientConfig::new("voxis-test/0.1");
    cfg.mode = Mode::Drive;
    cfg.drive_consent = true;
    let mut brain = Brain(brain_end);
    brain.say("session.created", json!({"session": "s_1", "brain": "voxis/0.2"}));
    let mut c = Client::new(cfg, client_end, backends);
    c.set_yield_gate(true);
    c.start(Duration::from_secs(1)).unwrap();
    let _create = brain.expect("session.create");
    assert!(c.capture_once().unwrap());
    brain.expect("media");
    brain.expect("media.frame.meta");

    // 1. Drive desktop input must NOT execute on command arrival or subsequent pump polls until UI ACKs yield.
    brain.say(
        "computer.commands",
        json!({
            "cmds": [
                {"cmd_id": "c1", "line": "click 120 140", "frame_seq": 1},
                {"cmd_id": "c2", "line": "type \"hi\"", "frame_seq": 1}
            ]
        }),
    );
    c.pump(T).unwrap();
    let seq1 = c.pending_yield_seq().expect("desktop action should require yield");
    c.pump(Duration::from_millis(20)).unwrap();
    assert!(
        h.posted.borrow().is_empty(),
        "desktop input executed before UI yield acknowledgement: {:?}",
        *h.posted.borrow()
    );
    assert!(brain.idle(), "command.results sent prematurely");

    // Stale/wrong yield ACK must be ignored.
    c.acknowledge_yield(seq1 + 77).unwrap();
    assert_eq!(c.pending_yield_seq(), Some(seq1));
    assert!(h.posted.borrow().is_empty());

    // Valid ACK clears gate and runs commands in FIFO order.
    c.acknowledge_yield(seq1).unwrap();
    assert_eq!(c.pending_yield_seq(), None);
    assert!(!h.posted.borrow().is_empty());
    let res1 = brain.expect("computer.command.results")["results"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(res1.len(), 2);
    assert_eq!(res1[0]["cmd_id"], json!("c1"));
    assert_eq!(res1[0]["ok"], json!(true));
    assert_eq!(res1[1]["cmd_id"], json!("c2"));
    assert_eq!(res1[1]["ok"], json!(true));

    // 2. Live non-input commands execute immediately without waiting for UI yield,
    // while Live desktop actions wait for yield ACK and execute in order across queued batches.
    h.posted.borrow_mut().clear();
    brain.say("live.state", json!({"on": true, "provider": "fake:live"}));
    c.pump(T).unwrap();
    brain.say(
        "computer.commands",
        json!({"cmds": [{"cmd_id": "say1", "line": "say \"hello\"", "frame_seq": 1}]}),
    );
    c.pump(T).unwrap();
    assert_eq!(c.pending_yield_seq(), None);
    let say_res = brain.expect("computer.command.results")["results"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(say_res[0]["cmd_id"], json!("say1"));

    // Batch 1 followed by Batch 2 while awaiting yield advances seq cleanly; stale ACK does not release Batch 2 early.
    brain.say(
        "computer.commands",
        json!({"cmds": [{"cmd_id": "live1", "line": "open \"notepad\"", "frame_seq": 1}]}),
    );
    c.pump(T).unwrap();
    let live_seq1 = c.pending_yield_seq().unwrap();
    assert!(h.opened.borrow().is_empty());

    brain.say(
        "computer.commands",
        json!({"cmds": [{"cmd_id": "live2", "line": "click 200 220", "frame_seq": 1}]}),
    );
    c.pump(T).unwrap();
    let live_seq2 = c.pending_yield_seq().unwrap();
    assert!(live_seq2 > live_seq1);

    c.acknowledge_yield(live_seq1).unwrap();
    assert!(h.opened.borrow().is_empty());
    assert!(h.posted.borrow().is_empty());

    c.acknowledge_yield(live_seq2).unwrap();
    assert_eq!(c.pending_yield_seq(), None);
    assert_eq!(*h.opened.borrow(), vec![("notepad".to_string(), Mode::Drive, None)]);
    assert!(!h.posted.borrow().is_empty());
    let live_res = brain.expect("computer.command.results")["results"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(live_res[0]["cmd_id"], json!("live1"));
    assert_eq!(live_res[1]["cmd_id"], json!("live2"));
}

#[test]
fn session_event_buffers_stay_bounded_preserve_safety_and_advance_total_results() {
    let (mut c, mut brain, _h) = session(Mode::DryRun, false);

    // Emit one critical safety Block event, then flood 600 routine Allow + Say + Label + Transcript + Error + Clock events.
    brain.say(
        "computer.safety.finished",
        json!({
            "cmd_id": "crit_block",
            "outcome": "block",
            "reason": "dangerous action"
        }),
    );
    c.pump(T).unwrap();

    for i in 0..600 {
        brain.say(
            "computer.safety.finished",
            json!({
                "cmd_id": format!("ok_{i}"),
                "outcome": "allow"
            }),
        );
        brain.say("say", json!({"text": format!("say_{i}")}));
        brain.say("computer.label.updated", json!({"label": format!("lbl_{i}")}));
        brain.say(
            "live.transcript",
            json!({"role": "agent", "text": format!("tr_{i}"), "final": true}),
        );
        brain.say("clock.report", json!({"cmd_id": format!("ck_{i}"), "obs": 1.0}));
        brain.say("error", json!({"code": "rate_limit", "message": format!("err_{i}")}));
        while c.pump(Duration::ZERO).unwrap().is_some() {}
    }
    c.pump(Duration::from_millis(50)).unwrap();
    while c.pump(Duration::ZERO).unwrap().is_some() {}

    assert!(c.safety_events.len() <= 512);
    assert!(
        c.safety_events
            .iter()
            .any(|(ev, _)| ev.cmd_id == "crit_block" && ev.outcome == Some(SafetyOutcome::Block)),
        "important safety Block event was silently evicted"
    );
    assert!(c.said.len() <= 256);
    assert_eq!(c.said.back().map(String::as_str), Some("say_599"));
    assert!(c.labels.len() <= 256);
    assert_eq!(c.labels.back().map(String::as_str), Some("lbl_599"));
    assert!(c.live_transcripts.len() <= 256);
    assert_eq!(c.live_transcripts.back().unwrap().text, "tr_599");
    assert!(c.clock_reports.len() <= 256);
    assert_eq!(c.clock_reports.back().unwrap().cmd_id, "ck_599");
    assert!(c.errors.len() <= 256);
    assert!(c.log.len() <= 512);
    assert_eq!(c.errors.back().unwrap().message, "err_599");

    // Emit > 256 commands: results deque remains bounded while total_results keeps incrementing.
    let mut seen_total = c.total_results();
    for i in 0..270 {
        let r = command(
            &mut brain,
            &mut c,
            json!([{"cmd_id": format!("r_{i}"), "line": "wait 0", "mode": "dry-run"}]),
        );
        assert_eq!(r.len(), 1);
        assert!(c.total_results() > seen_total);
        seen_total = c.total_results();
    }
    assert_eq!(seen_total, 270);
    assert!(c.results.len() <= 256);
    assert_eq!(c.results.back().unwrap().cmd_id, "r_269");

    let drained = c.drain_consumed_events();
    assert!(!drained.is_empty());
    assert!(c.log.is_empty());
    assert!(c.said.is_empty());
    assert!(c.labels.is_empty());
    assert!(c.live_transcripts.is_empty());
    assert!(c.safety_events.is_empty());
    assert!(c.clock_reports.is_empty());
    assert!(c.errors.is_empty());
}
