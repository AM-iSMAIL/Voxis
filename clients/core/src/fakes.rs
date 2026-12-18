//! Fake OS backends: a fixture frame, a scripted accessibility tree, an input
//! recorder, shell/clipboard, overlay/draw board, and audio/live seams. They run
//! on any OS and never touch the real screen, pointer, keyboard, clipboard, or
//! audio devices.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use crate::backend::{
    Accessibility, AudioBackend, AxAction, Backends, Capture, Frame, Input, OverlayBackend, ShellBackend,
};
use crate::lines::{DrawCommand, DrawShape};
use crate::plan::{Held, Mapping, PlannedEvent};
use crate::privacy::{AxNode, CapturePlan, ProcessProbe, TargetBinding, WindowInfo};
use crate::protocol::{
    AxElement, AxFocus, ClockReport, ConfirmReply, ConfirmRequest, DisplayInfo, DrawBy, DrawEvent, DrawKind, InkDraw,
    LabelUpdated, LiveActivity, LiveState, LiveTranscript, Mode, SafetyEvent, TaskUpdated,
};

/// 1280x800 JPEG: white, a blue button-sized block in the middle.
pub const FIXTURE_JPEG: &[u8] = include_bytes!("../fixtures/frame.jpg");
pub const FIXTURE_SIZE: [u32; 2] = [1280, 800];

pub struct FakeCapture {
    pub display: DisplayInfo,
    pub windows: Vec<WindowInfo>,
    /// The owner the next frames report (Private mode). None = full screen.
    pub owner: Option<TargetBinding>,
    pub grabs: Rc<RefCell<u32>>,
}

impl FakeCapture {
    pub fn new() -> Self {
        FakeCapture {
            display: DisplayInfo {
                id: 1,
                width_pt: 1280.0,
                height_pt: 800.0,
                scale: 1.0,
                origin: [0.0, 0.0],
            },
            windows: Vec::new(),
            owner: None,
            grabs: Rc::new(RefCell::new(0)),
        }
    }
}

impl Default for FakeCapture {
    fn default() -> Self {
        Self::new()
    }
}

impl Capture for FakeCapture {
    fn displays(&self) -> Vec<DisplayInfo> {
        vec![self.display.clone()]
    }
    fn display_bounds(&self, display: u32) -> Option<[f64; 4]> {
        (display == self.display.id).then_some([
            self.display.origin[0],
            self.display.origin[1],
            self.display.width_pt,
            self.display.height_pt,
        ])
    }
    fn windows(&self) -> Vec<WindowInfo> {
        self.windows.clone()
    }
    fn grab(&mut self, _display: u32, plan: &CapturePlan) -> Result<Frame, String> {
        *self.grabs.borrow_mut() += 1;
        // The fixture stands in for whatever the plan allows; Private-mode
        // frames report the owner the test set.
        let owner = if plan.keep.is_some() { self.owner } else { None };
        Ok(Frame {
            jpeg: FIXTURE_JPEG.to_vec(),
            width: FIXTURE_SIZE[0],
            height: FIXTURE_SIZE[1],
            owner,
        })
    }
}

#[derive(Default)]
pub struct FakeAccessibility {
    pub tree: Rc<RefCell<Vec<AxNode>>>,
    pub acted: Rc<RefCell<Vec<(String, AxAction)>>>,
    pub reads: Rc<RefCell<Vec<TargetBinding>>>,
    pub fail_ax_focus: Rc<RefCell<bool>>,
    pub focused: Rc<RefCell<Option<AxFocus>>>,
}

impl Accessibility for FakeAccessibility {
    fn tree(&mut self, target: TargetBinding, _region: [f64; 4], _frame: [u32; 2]) -> Result<Vec<AxNode>, String> {
        self.reads.borrow_mut().push(target);
        Ok(self.tree.borrow().clone())
    }
    fn act(&mut self, _target: TargetBinding, element: &AxElement, action: &AxAction) -> Result<&'static str, String> {
        if *self.fail_ax_focus.borrow() {
            return Err("element refused AX focus".into());
        }
        let name = element.title.clone().or(element.label.clone()).unwrap_or_default();
        self.acted.borrow_mut().push((name, action.clone()));
        Ok(match action {
            AxAction::Press => "ax-press",
            AxAction::Focus => "ax-focus",
            AxAction::Insert(_) => "ax-insert",
        })
    }
    fn focused_element(&mut self, _target: Option<TargetBinding>) -> Option<AxFocus> {
        self.focused.borrow().clone()
    }
}

/// Records what would be posted and what the agent would hold. `fail_after`
/// makes the next post stop after that many events, like a SendInput call
/// that Windows cuts short; the fake then releases, as a real backend must.
#[derive(Default)]
pub struct FakeInput {
    pub posted: Rc<RefCell<Vec<(Mode, PlannedEvent)>>>,
    pub held: Rc<RefCell<Held>>,
    /// Every release, with what it let go of.
    pub released: Rc<RefCell<Vec<Vec<String>>>>,
    pub fail_after: Rc<RefCell<Option<usize>>>,
}

impl Input for FakeInput {
    fn name(&self) -> &'static str {
        "fake"
    }
    fn post(
        &mut self,
        events: &[PlannedEvent],
        mode: Mode,
        target: Option<TargetBinding>,
    ) -> Result<&'static str, String> {
        assert!(
            !mode.posts_nothing(),
            "dry-run and guide must never reach an input backend"
        );
        let cut = self.fail_after.borrow_mut().take();
        for e in events.iter().take(cut.unwrap_or(usize::MAX)) {
            self.posted.borrow_mut().push((mode, e.clone()));
            self.held.borrow_mut().apply(e);
        }
        if cut.is_some_and(|n| n < events.len()) {
            self.release_all()?;
            return Err("input: blocked part way (fake)".into());
        }
        Ok(if mode == Mode::Background && target.is_some() {
            "pid-events"
        } else {
            "hid-events"
        })
    }
    fn held(&self) -> Vec<String> {
        self.held.borrow().names()
    }
    fn release_all(&mut self) -> Result<Vec<String>, String> {
        let ups = self.held.borrow().release_events();
        self.release_with(ups)
    }
    fn let_go(&mut self) -> Result<Vec<String>, String> {
        let ups = self.held.borrow().let_go_events();
        self.release_with(ups)
    }
}

impl FakeInput {
    fn release_with(&mut self, ups: Vec<PlannedEvent>) -> Result<Vec<String>, String> {
        let names = self.held.borrow().names();
        let mode = self.posted.borrow().last().map(|(m, _)| *m).unwrap_or(Mode::Drive);
        self.posted.borrow_mut().extend(ups.into_iter().map(|e| (mode, e)));
        self.held.borrow_mut().clear();
        self.released.borrow_mut().push(names.clone());
        Ok(names)
    }
}

#[derive(Default, Clone)]
pub struct FakeProbe {
    pub alive: Rc<RefCell<HashMap<u32, u64>>>,
}

impl ProcessProbe for FakeProbe {
    fn start_time(&self, pid: u32) -> Option<u64> {
        self.alive.borrow().get(&pid).copied()
    }
}

pub type OpenRecord = (String, Mode, Option<String>);
pub type DrawnRecord = (DrawCommand, Option<AxElement>);

#[derive(Default)]
pub struct FakeShell {
    pub opened: Rc<RefCell<Vec<OpenRecord>>>,
    pub open_error: Rc<RefCell<Option<String>>>,
    pub copied_pngs: Rc<RefCell<Vec<Vec<u8>>>>,
    pub frontmost: Rc<RefCell<Option<(u32, String)>>>,
    pub frontmost_bundle: Rc<RefCell<Option<String>>>,
}

impl ShellBackend for FakeShell {
    fn open_target(&mut self, target: &str, mode: Mode, bound_app: Option<&str>) -> Result<&'static str, String> {
        if let Some(err) = self.open_error.borrow().clone() {
            return Err(err);
        }
        self.opened
            .borrow_mut()
            .push((target.to_string(), mode, bound_app.map(str::to_string)));
        Ok("workspace")
    }
    fn copy_image(&mut self, png_bytes: &[u8], _mode: Mode) -> Result<&'static str, String> {
        self.copied_pngs.borrow_mut().push(png_bytes.to_vec());
        Ok("clipboard")
    }
    fn frontmost_app(&mut self) -> Option<(u32, String)> {
        self.frontmost.borrow().clone()
    }
    fn frontmost_bundle(&mut self) -> Option<String> {
        self.frontmost_bundle.borrow().clone()
    }
}

pub struct FakeOverlay {
    pub supports_draw: Rc<RefCell<bool>>,
    pub draw_visible: Rc<RefCell<bool>>,
    pub draw_paused: Rc<RefCell<bool>>,
    pub secure_rects: Rc<RefCell<Vec<[i64; 4]>>>,
    pub labels: Rc<RefCell<Vec<LabelUpdated>>>,
    pub said: Rc<RefCell<Vec<String>>>,
    pub safety: Rc<RefCell<Vec<(SafetyEvent, bool)>>>,
    pub drawn: Rc<RefCell<Vec<DrawnRecord>>>,
    pub drawn_history: Rc<RefCell<Vec<DrawnRecord>>>,
    pub ink_draws: Rc<RefCell<Vec<InkDraw>>>,
    pub clock_reports: Rc<RefCell<Vec<ClockReport>>>,
    pub tasks: Rc<RefCell<Vec<TaskUpdated>>>,
    pub live_states: Rc<RefCell<Vec<LiveState>>>,
    pub live_transcripts: Rc<RefCell<Vec<LiveTranscript>>>,
    pub live_activities: Rc<RefCell<Vec<LiveActivity>>>,
    pub confirm_requests: Rc<RefCell<Vec<ConfirmRequest>>>,
    pub overlay_confirm: Rc<RefCell<bool>>,
    pub confirm_replies: Rc<RefCell<Vec<ConfirmReply>>>,
    pub draw_events: Rc<RefCell<Vec<DrawEvent>>>,
}

impl Default for FakeOverlay {
    fn default() -> Self {
        FakeOverlay {
            supports_draw: Rc::new(RefCell::new(true)),
            draw_visible: Rc::new(RefCell::new(true)),
            draw_paused: Rc::new(RefCell::new(false)),
            secure_rects: Rc::new(RefCell::new(Vec::new())),
            labels: Rc::new(RefCell::new(Vec::new())),
            said: Rc::new(RefCell::new(Vec::new())),
            safety: Rc::new(RefCell::new(Vec::new())),
            drawn: Rc::new(RefCell::new(Vec::new())),
            drawn_history: Rc::new(RefCell::new(Vec::new())),
            ink_draws: Rc::new(RefCell::new(Vec::new())),
            clock_reports: Rc::new(RefCell::new(Vec::new())),
            tasks: Rc::new(RefCell::new(Vec::new())),
            live_states: Rc::new(RefCell::new(Vec::new())),
            live_transcripts: Rc::new(RefCell::new(Vec::new())),
            live_activities: Rc::new(RefCell::new(Vec::new())),
            confirm_requests: Rc::new(RefCell::new(Vec::new())),
            overlay_confirm: Rc::new(RefCell::new(false)),
            confirm_replies: Rc::new(RefCell::new(Vec::new())),
            draw_events: Rc::new(RefCell::new(Vec::new())),
        }
    }
}

fn draw_rect(cmd: &DrawCommand, element: Option<&AxElement>) -> Option<[i64; 4]> {
    if let Some(el) = element {
        return Some([el.x, el.y, el.w, el.h]);
    }
    let n = &cmd.nums;
    match cmd.shape {
        DrawShape::Box | DrawShape::Highlight | DrawShape::Ellipse | DrawShape::Erase if n.len() == 4 => {
            Some([n[0], n[1], n[2], n[3]])
        }
        DrawShape::Circle if n.len() == 3 => Some([n[0] - n[2], n[1] - n[2], n[2] * 2, n[2] * 2]),
        DrawShape::Line | DrawShape::Arrow if n.len() == 4 => {
            let x1 = n[0].min(n[2]);
            let y1 = n[1].min(n[3]);
            let x2 = n[0].max(n[2]);
            let y2 = n[1].max(n[3]);
            Some([x1, y1, (x2 - x1).max(1), (y2 - y1).max(1)])
        }
        DrawShape::Stroke if n.len() >= 4 => {
            let (mut min_x, mut min_y, mut max_x, mut max_y) = (i64::MAX, i64::MAX, i64::MIN, i64::MIN);
            for p in n.chunks_exact(2) {
                min_x = min_x.min(p[0]);
                min_y = min_y.min(p[1]);
                max_x = max_x.max(p[0]);
                max_y = max_y.max(p[1]);
            }
            Some([min_x, min_y, (max_x - min_x).max(1), (max_y - min_y).max(1)])
        }
        DrawShape::Pen | DrawShape::Marker if n.len() >= 4 => {
            let (mut cx, mut cy) = (n[0], n[1]);
            let (mut min_x, mut min_y, mut max_x, mut max_y) = (cx, cy, cx, cy);
            for m in n[2..].chunks_exact(2) {
                cx += m[0];
                cy += m[1];
                min_x = min_x.min(cx);
                min_y = min_y.min(cy);
                max_x = max_x.max(cx);
                max_y = max_y.max(cy);
            }
            Some([min_x, min_y, (max_x - min_x).max(1), (max_y - min_y).max(1)])
        }
        DrawShape::Step | DrawShape::Label | DrawShape::Card | DrawShape::Text | DrawShape::Answer if n.len() == 2 => {
            Some([n[0] - 10, n[1] - 10, 20, 20])
        }
        _ => None,
    }
}

fn rects_overlap(a: [i64; 4], b: [i64; 4]) -> bool {
    a[0] < b[0] + b[2] && a[0] + a[2] > b[0] && a[1] < b[1] + b[3] && a[1] + a[3] > b[1]
}

impl OverlayBackend for FakeOverlay {
    fn supports_draw(&self) -> bool {
        *self.supports_draw.borrow()
    }
    fn draw_visible(&self) -> bool {
        *self.draw_visible.borrow()
    }
    fn on_label(&mut self, label: &LabelUpdated) {
        self.labels.borrow_mut().push(label.clone());
    }
    fn on_say(&mut self, text: &str) {
        self.said.borrow_mut().push(text.to_string());
    }
    fn on_safety_started(&mut self, ev: &SafetyEvent) {
        self.safety.borrow_mut().push((ev.clone(), false));
    }
    fn on_safety_finished(&mut self, ev: &SafetyEvent) {
        self.safety.borrow_mut().push((ev.clone(), true));
    }
    fn on_draw_line(
        &mut self,
        cmd: &DrawCommand,
        element: Option<&AxElement>,
        _mapping: Option<&Mapping>,
    ) -> Result<(), String> {
        if cmd.shape == DrawShape::Clear {
            self.drawn.borrow_mut().clear();
            self.drawn_history
                .borrow_mut()
                .push((cmd.clone(), element.cloned()));
            return Ok(());
        }
        if cmd.shape == DrawShape::Erase {
            let mut board = self.drawn.borrow_mut();
            if let Some(id) = &cmd.id {
                board.retain(|(d, _)| d.id.as_ref() != Some(id));
            } else if cmd.nums.len() == 4 {
                let target = [cmd.nums[0], cmd.nums[1], cmd.nums[2], cmd.nums[3]];
                board.retain(|(d, el)| !draw_rect(d, el.as_ref()).is_some_and(|r| rects_overlap(r, target)));
            }
            self.drawn_history
                .borrow_mut()
                .push((cmd.clone(), element.cloned()));
            return Ok(());
        }
        if *self.draw_paused.borrow() {
            return Err("draw_paused: the user turned drawing off".into());
        }
        if let Some(r) = draw_rect(cmd, element)
            && self.secure_rects.borrow().iter().any(|s| rects_overlap(r, *s))
        {
            return Err("draw_secure_field: never drawn over a password field".into());
        }
        let mut board = self.drawn.borrow_mut();
        let is_kept = cmd.keep || cmd.shape == DrawShape::Answer;
        let kept_count = board
            .iter()
            .filter(|(d, _)| d.keep || d.shape == DrawShape::Answer)
            .count();
        if let Some(id) = &cmd.id
            && let Some(pos) = board.iter().position(|(d, _)| d.id.as_ref() == Some(id))
        {
            let was_kept = board[pos].0.keep || board[pos].0.shape == DrawShape::Answer;
            if is_kept && !was_kept && kept_count >= 8 {
                return Err("draw_limit: at most 8 kept drawings".into());
            }
            board[pos] = (cmd.clone(), element.cloned());
            self.drawn_history
                .borrow_mut()
                .push((cmd.clone(), element.cloned()));
            return Ok(());
        }
        if is_kept && kept_count >= 8 {
            return Err("draw_limit: at most 8 kept drawings; erase some first".into());
        }
        while board.len() >= 24 {
            let Some(pos) = board
                .iter()
                .position(|(d, _)| !(d.keep || d.shape == DrawShape::Answer))
            else {
                return Err("draw_limit: 24 drawings on screen; clear first".into());
            };
            board.remove(pos);
        }
        board.push((cmd.clone(), element.cloned()));
        self.drawn_history
            .borrow_mut()
            .push((cmd.clone(), element.cloned()));
        Ok(())
    }
    fn on_ink_draw(&mut self, ink: &InkDraw) {
        self.ink_draws.borrow_mut().push(ink.clone());
    }
    fn on_clock_report(&mut self, report: &ClockReport) {
        self.clock_reports.borrow_mut().push(report.clone());
    }
    fn on_task_updated(&mut self, task: &TaskUpdated) {
        self.tasks.borrow_mut().push(task.clone());
    }
    fn on_live_state(&mut self, state: &LiveState) {
        self.live_states.borrow_mut().push(state.clone());
    }
    fn on_live_transcript(&mut self, transcript: &LiveTranscript) {
        self.live_transcripts.borrow_mut().push(transcript.clone());
    }
    fn on_live_activity(&mut self, activity: &LiveActivity) {
        self.live_activities.borrow_mut().push(activity.clone());
    }
    fn clear_drawings(&mut self, by_user: bool) {
        let mut board = self.drawn.borrow_mut();
        if !board.is_empty() {
            board.clear();
            self.draw_events.borrow_mut().push(DrawEvent {
                kind: DrawKind::Cleared,
                ids: None,
                by: Some(if by_user { DrawBy::User } else { DrawBy::Client }),
            });
        }
    }
    fn request_confirm(&mut self, req: &ConfirmRequest) -> bool {
        self.confirm_requests.borrow_mut().push(req.clone());
        *self.overlay_confirm.borrow()
    }
    fn poll_confirm_replies(&mut self) -> Vec<ConfirmReply> {
        std::mem::take(&mut *self.confirm_replies.borrow_mut())
    }
    fn poll_draw_events(&mut self) -> Vec<DrawEvent> {
        std::mem::take(&mut *self.draw_events.borrow_mut())
    }
}

pub struct FakeAudio {
    pub caps: Rc<RefCell<Vec<String>>>,
    pub mic_active: Rc<RefCell<bool>>,
    pub mic_queue: Rc<RefCell<Vec<u8>>>,
    pub voice_out: Rc<RefCell<Vec<Vec<u8>>>>,
    pub voice_flushes: Rc<RefCell<u32>>,
    pub spoken: Rc<RefCell<Vec<String>>>,
    pub speaking_stopped: Rc<RefCell<u32>>,
    pub fallback_transcript: Rc<RefCell<Option<String>>>,
}

impl Default for FakeAudio {
    fn default() -> Self {
        FakeAudio {
            caps: Rc::new(RefCell::new(vec!["live".into(), "voice.out".into()])),
            mic_active: Rc::new(RefCell::new(false)),
            mic_queue: Rc::new(RefCell::new(Vec::new())),
            voice_out: Rc::new(RefCell::new(Vec::new())),
            voice_flushes: Rc::new(RefCell::new(0)),
            spoken: Rc::new(RefCell::new(Vec::new())),
            speaking_stopped: Rc::new(RefCell::new(0)),
            fallback_transcript: Rc::new(RefCell::new(None)),
        }
    }
}

impl AudioBackend for FakeAudio {
    fn start_mic(&mut self) -> Result<(), String> {
        *self.mic_active.borrow_mut() = true;
        Ok(())
    }
    fn drain_mic_pcm(&mut self) -> Vec<u8> {
        std::mem::take(&mut *self.mic_queue.borrow_mut())
    }
    fn stop_mic(&mut self) {
        *self.mic_active.borrow_mut() = false;
    }
    fn play_voice_pcm(&mut self, pcm: &[u8]) {
        self.voice_out.borrow_mut().push(pcm.to_vec());
    }
    fn flush_voice(&mut self) {
        *self.voice_flushes.borrow_mut() += 1;
    }
    fn speak_text(&mut self, text: &str) {
        self.spoken.borrow_mut().push(text.to_string());
    }
    fn stop_speaking(&mut self) {
        *self.speaking_stopped.borrow_mut() += 1;
    }
    fn transcribe_fallback(&mut self, pcm: &[u8]) -> Option<String> {
        if pcm.is_empty() {
            return None;
        }
        self.fallback_transcript.borrow().clone()
    }
    fn capabilities(&self) -> Vec<String> {
        self.caps.borrow().clone()
    }
}

/// Handles to inspect the fakes after they are boxed into `Backends`.
pub struct FakeHandles {
    pub grabs: Rc<RefCell<u32>>,
    pub tree: Rc<RefCell<Vec<AxNode>>>,
    pub acted: Rc<RefCell<Vec<(String, AxAction)>>>,
    pub ax_reads: Rc<RefCell<Vec<TargetBinding>>>,
    pub fail_ax_focus: Rc<RefCell<bool>>,
    pub focused: Rc<RefCell<Option<AxFocus>>>,
    pub posted: Rc<RefCell<Vec<(Mode, PlannedEvent)>>>,
    pub held: Rc<RefCell<Held>>,
    pub released: Rc<RefCell<Vec<Vec<String>>>>,
    pub fail_after: Rc<RefCell<Option<usize>>>,
    pub alive: Rc<RefCell<HashMap<u32, u64>>>,
    pub opened: Rc<RefCell<Vec<OpenRecord>>>,
    pub open_error: Rc<RefCell<Option<String>>>,
    pub copied_pngs: Rc<RefCell<Vec<Vec<u8>>>>,
    pub frontmost: Rc<RefCell<Option<(u32, String)>>>,
    pub frontmost_bundle: Rc<RefCell<Option<String>>>,
    pub supports_draw: Rc<RefCell<bool>>,
    pub draw_visible: Rc<RefCell<bool>>,
    pub draw_paused: Rc<RefCell<bool>>,
    pub secure_rects: Rc<RefCell<Vec<[i64; 4]>>>,
    pub overlay_labels: Rc<RefCell<Vec<LabelUpdated>>>,
    pub overlay_said: Rc<RefCell<Vec<String>>>,
    pub safety: Rc<RefCell<Vec<(SafetyEvent, bool)>>>,
    pub drawn: Rc<RefCell<Vec<DrawnRecord>>>,
    pub drawn_history: Rc<RefCell<Vec<DrawnRecord>>>,
    pub ink_draws: Rc<RefCell<Vec<InkDraw>>>,
    pub clock_reports: Rc<RefCell<Vec<ClockReport>>>,
    pub tasks: Rc<RefCell<Vec<TaskUpdated>>>,
    pub live_states: Rc<RefCell<Vec<LiveState>>>,
    pub live_transcripts: Rc<RefCell<Vec<LiveTranscript>>>,
    pub live_activities: Rc<RefCell<Vec<LiveActivity>>>,
    pub confirm_requests: Rc<RefCell<Vec<ConfirmRequest>>>,
    pub overlay_confirm: Rc<RefCell<bool>>,
    pub confirm_replies: Rc<RefCell<Vec<ConfirmReply>>>,
    pub draw_events: Rc<RefCell<Vec<DrawEvent>>>,
    pub audio_caps: Rc<RefCell<Vec<String>>>,
    pub mic_active: Rc<RefCell<bool>>,
    pub mic_queue: Rc<RefCell<Vec<u8>>>,
    pub voice_out: Rc<RefCell<Vec<Vec<u8>>>>,
    pub voice_flushes: Rc<RefCell<u32>>,
    pub spoken: Rc<RefCell<Vec<String>>>,
    pub speaking_stopped: Rc<RefCell<u32>>,
    pub fallback_transcript: Rc<RefCell<Option<String>>>,
}

/// Fake backends. `target` makes the fake capture report frames from that
/// app instance and lists one window for it; it is also alive in the probe.
pub fn backends(target: Option<TargetBinding>) -> (Backends, FakeHandles) {
    let mut capture = FakeCapture::new();
    let probe = FakeProbe::default();
    if let Some(t) = target {
        capture.owner = Some(t);
        capture.windows.push(WindowInfo {
            owner: t,
            rect: [100.0, 100.0, 800.0, 500.0],
            on_screen: true,
        });
        probe.alive.borrow_mut().insert(t.pid, t.start_time);
    }
    let ax = FakeAccessibility::default();
    let input = FakeInput::default();
    let shell = FakeShell::default();
    let overlay = FakeOverlay::default();
    let audio = FakeAudio::default();
    let handles = FakeHandles {
        grabs: capture.grabs.clone(),
        tree: ax.tree.clone(),
        acted: ax.acted.clone(),
        ax_reads: ax.reads.clone(),
        fail_ax_focus: ax.fail_ax_focus.clone(),
        focused: ax.focused.clone(),
        posted: input.posted.clone(),
        held: input.held.clone(),
        released: input.released.clone(),
        fail_after: input.fail_after.clone(),
        alive: probe.alive.clone(),
        opened: shell.opened.clone(),
        open_error: shell.open_error.clone(),
        copied_pngs: shell.copied_pngs.clone(),
        frontmost: shell.frontmost.clone(),
        frontmost_bundle: shell.frontmost_bundle.clone(),
        supports_draw: overlay.supports_draw.clone(),
        draw_visible: overlay.draw_visible.clone(),
        draw_paused: overlay.draw_paused.clone(),
        secure_rects: overlay.secure_rects.clone(),
        overlay_labels: overlay.labels.clone(),
        overlay_said: overlay.said.clone(),
        safety: overlay.safety.clone(),
        drawn: overlay.drawn.clone(),
        drawn_history: overlay.drawn_history.clone(),
        ink_draws: overlay.ink_draws.clone(),
        clock_reports: overlay.clock_reports.clone(),
        tasks: overlay.tasks.clone(),
        live_states: overlay.live_states.clone(),
        live_transcripts: overlay.live_transcripts.clone(),
        live_activities: overlay.live_activities.clone(),
        confirm_requests: overlay.confirm_requests.clone(),
        overlay_confirm: overlay.overlay_confirm.clone(),
        confirm_replies: overlay.confirm_replies.clone(),
        draw_events: overlay.draw_events.clone(),
        audio_caps: audio.caps.clone(),
        mic_active: audio.mic_active.clone(),
        mic_queue: audio.mic_queue.clone(),
        voice_out: audio.voice_out.clone(),
        voice_flushes: audio.voice_flushes.clone(),
        spoken: audio.spoken.clone(),
        speaking_stopped: audio.speaking_stopped.clone(),
        fallback_transcript: audio.fallback_transcript.clone(),
    };
    (
        Backends {
            capture: Box::new(capture),
            ax: Box::new(ax),
            input: Box::new(input),
            probe: Box::new(probe),
            shell: Box::new(shell),
            overlay: Box::new(overlay),
            audio: Box::new(audio),
        },
        handles,
    )
}
