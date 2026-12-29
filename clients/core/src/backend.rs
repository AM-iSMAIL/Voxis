//! The OS seams. Each client implements these for its platform; `fakes`
//! implements them for tests on any OS.

use crate::lines::DrawCommand;
use crate::plan::{Mapping, PlannedEvent};
use crate::privacy::{AxNode, CapturePlan, ProcessProbe, TargetBinding, WindowInfo};
use crate::protocol::{
    AxElement, AxFocus, ClockReport, ConfirmReply, ConfirmRequest, DisplayInfo, DrawEvent, InkDraw, LabelUpdated,
    LiveActivity, LiveState, LiveTranscript, Mode, SafetyEvent, TaskUpdated,
};

/// One encoded frame.
#[derive(Debug, Clone)]
pub struct Frame {
    pub jpeg: Vec<u8>,
    pub width: u32,
    pub height: u32,
    /// The process the pixels came from: Some(binding) for a Private-mode
    /// frame built only from that process's windows, None for full screen.
    pub owner: Option<TargetBinding>,
}

pub trait Capture {
    /// Re-read the display layout before bounds are used for a frame
    /// (#748). Default: no-op for backends that already read live
    /// coordinates (X11) or cannot change (portal snapshots). The session
    /// calls this at the top of every capture cycle.
    fn refresh(&mut self) {}
    fn displays(&self) -> Vec<DisplayInfo>;
    /// `[x, y, w, h]` of a display in global points.
    fn display_bounds(&self, display: u32) -> Option<[f64; 4]>;
    /// Top-level windows with their owning process (for Private mode).
    fn windows(&self) -> Vec<WindowInfo>;
    /// Capture what `plan` allows: its region, masked to `plan.keep` when set.
    /// Windows: Windows.Graphics.Capture (per window in Private mode).
    /// Linux: X11 per-window capture, or the ScreenCast portal on Wayland.
    fn grab(&mut self, display: u32, plan: &CapturePlan) -> Result<Frame, String>;
}

#[derive(Debug, Clone, PartialEq)]
pub enum AxAction {
    Press,
    Focus,
    Insert(String),
}

pub trait Accessibility {
    /// The bound target's accessibility tree, rects in pixels of the frame
    /// that shows `region` at `frame` size. Reads only that process.
    /// Windows: UI Automation. Linux: AT-SPI.
    fn tree(&mut self, target: TargetBinding, region: [f64; 4], frame: [u32; 2]) -> Result<Vec<AxNode>, String>;
    /// Act on an element without the pointer (invoke, focus, set value).
    /// Returns the `observed.via` value: ax-press, ax-focus, ax-insert, ax-value.
    fn act(&mut self, target: TargetBinding, element: &AxElement, action: &AxAction) -> Result<&'static str, String>;
    /// Act on an element honoring `ax_only`: when `ax_only` is true and AX
    /// focus/action fails, refuse with `ax_focus_failed` rather than falling
    /// back to coordinates.
    fn act_with_options(
        &mut self,
        target: TargetBinding,
        element: &AxElement,
        action: &AxAction,
        ax_only: bool,
    ) -> Result<&'static str, String> {
        let res = self.act(target, element, action);
        if ax_only {
            res.map_err(|e| {
                if e == "stale_target"
                    || e == "element_disabled"
                    || e == "no_target_app"
                    || e == "off_target_element"
                    || e == "background_focus"
                    || e.starts_with("ax_focus_failed")
                {
                    e
                } else {
                    format!("ax_focus_failed: {e}")
                }
            })
        } else {
            res
        }
    }
    /// The currently focused element in the target (or frontmost) app for `client.state.ax_focus`.
    fn focused_element(&mut self, _target: Option<TargetBinding>) -> Option<AxFocus> {
        None
    }
}

pub trait Input {
    /// `input_backend` in session.create.
    fn name(&self) -> &'static str;
    /// Post events. Background mode delivers to `target` only (no pointer
    /// takeover); drive mode posts system input. Returns `observed.via`.
    fn post(
        &mut self,
        events: &[PlannedEvent],
        mode: Mode,
        target: Option<TargetBinding>,
    ) -> Result<&'static str, String>;
    /// Keys and buttons the agent holds down now (`plan::Held::names`). A
    /// backend that posts system input tracks them, leaves them out of its
    /// "user holds a modifier" check, and lets go of them in `release_all`.
    fn held(&self) -> Vec<String> {
        Vec::new()
    }
    /// Let go of everything the agent holds; returns what was released. The
    /// session calls it on Esc twice, user takeover, a failed post, `release
    /// all` and exit. A backend whose post fails part way through also
    /// releases before returning the error.
    fn release_all(&mut self) -> Result<Vec<String>, String> {
        Ok(Vec::new())
    }
    /// Let go as a stop does (Esc twice, takeover, a failed post, exit): a
    /// held mouse button first goes back to where it went down
    /// (`Held::let_go_events`), so the control it was dragged onto does not
    /// fire. Backends that hold a button override it.
    fn let_go(&mut self) -> Result<Vec<String>, String> {
        self.release_all()
    }
}

/// OS shell, clipboard, and frontmost application queries.
pub trait ShellBackend {
    /// Open (or bring forward) an app, folder, or safe URL (`http`, `https`, `mailto`).
    fn open_target(&mut self, _target: &str, _mode: Mode, _bound_app: Option<&str>) -> Result<&'static str, String> {
        Err("bad_command: this client cannot open apps or folders yet".into())
    }
    /// Write a PNG image cut by the brain (`copy X Y W H`) to the OS clipboard.
    fn copy_image(&mut self, _png_bytes: &[u8], _mode: Mode) -> Result<&'static str, String> {
        Err("bad_command: this client cannot write images to the clipboard yet".into())
    }
    /// Current foreground OS application `(pid, display_name)`.
    fn frontmost_app(&mut self) -> Option<(u32, String)> {
        None
    }
    /// Current OS media playback state (e.g. `"playing: Title"`, `"paused: Title"`).
    fn media_state(&mut self) -> Option<String> {
        None
    }
    /// Current foreground app bundle id or executable identifier (capped at 255 bytes).
    fn frontmost_bundle(&mut self) -> Option<String> {
        None
    }
}

#[derive(Default)]
pub struct NoopShell;
impl ShellBackend for NoopShell {}

/// Overlay UI, buddy feedback, Guide drawings, and interactive confirmations.
pub trait OverlayBackend {
    fn supports_draw(&self) -> bool {
        false
    }
    fn draw_visible(&self) -> bool {
        false
    }
    fn on_label(&mut self, _label: &LabelUpdated) {}
    fn on_say(&mut self, _text: &str) {}
    fn on_safety_started(&mut self, _ev: &SafetyEvent) {}
    fn on_safety_finished(&mut self, _ev: &SafetyEvent) {}
    fn on_target_action(&mut self, _x: f64, _y: f64) {}
    fn on_open_target(&mut self, _target: &str) {}
    fn on_frame_mapping(&mut self, _mapping: &Mapping) {}
    fn on_draw_line(
        &mut self,
        _cmd: &DrawCommand,
        _element: Option<&AxElement>,
        _mapping: Option<&Mapping>,
    ) -> Result<(), String> {
        Ok(())
    }
    fn on_ink_draw(&mut self, _ink: &InkDraw) {}
    fn on_clock_report(&mut self, _report: &ClockReport) {}
    fn on_task_updated(&mut self, _task: &TaskUpdated) {}
    fn on_live_state(&mut self, _state: &LiveState) {}
    fn on_live_transcript(&mut self, _transcript: &LiveTranscript) {}
    fn on_live_activity(&mut self, _activity: &LiveActivity) {}
    fn clear_drawings(&mut self, _by_user: bool) {}
    /// Return `true` when the overlay handles the confirmation asynchronously
    /// and delivers replies through `poll_confirm_replies`.
    fn request_confirm(&mut self, _req: &ConfirmRequest) -> bool {
        false
    }
    fn poll_confirm_replies(&mut self) -> Vec<ConfirmReply> {
        Vec::new()
    }
    fn poll_draw_events(&mut self) -> Vec<DrawEvent> {
        Vec::new()
    }
}

#[derive(Default)]
pub struct NoopOverlay;
impl OverlayBackend for NoopOverlay {}

/// Microphone capture, Live voice playback, TTS for `say`, and on-device speech fallback.
pub trait AudioBackend {
    fn start_mic(&mut self) -> Result<(), String> {
        Err("microphone unavailable".into())
    }
    fn drain_mic_pcm(&mut self) -> Vec<u8> {
        Vec::new()
    }
    fn stop_mic(&mut self) {}
    fn play_voice_pcm(&mut self, _pcm: &[u8]) {}
    fn flush_voice(&mut self) {}
    fn speak_text(&mut self, _text: &str) {}
    fn stop_speaking(&mut self) {}
    fn transcribe_fallback(&mut self, _pcm: &[u8]) -> Option<String> {
        None
    }
    fn capabilities(&self) -> Vec<String> {
        Vec::new()
    }
}

#[derive(Default)]
pub struct NoopAudio;
impl AudioBackend for NoopAudio {}

/// Every OS seam a client needs, boxed so the session is OS-neutral.
pub struct Backends {
    pub capture: Box<dyn Capture>,
    pub ax: Box<dyn Accessibility>,
    pub input: Box<dyn Input>,
    pub probe: Box<dyn ProcessProbe>,
    pub shell: Box<dyn ShellBackend>,
    pub overlay: Box<dyn OverlayBackend>,
    pub audio: Box<dyn AudioBackend>,
}

impl Backends {
    pub fn new(
        capture: Box<dyn Capture>,
        ax: Box<dyn Accessibility>,
        input: Box<dyn Input>,
        probe: Box<dyn ProcessProbe>,
    ) -> Self {
        Backends {
            capture,
            ax,
            input,
            probe,
            shell: Box::new(NoopShell),
            overlay: Box::new(NoopOverlay),
            audio: Box::new(NoopAudio),
        }
    }
}
