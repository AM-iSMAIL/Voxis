//! 60Hz Direct2D/Win32 per-monitor layered overlay:
//! - Drop Buddy (8 states, quadratic Bezier Flight, trail, ripple, burst, breath, shake)
//! - LabelPill (state dot, label, Stop button)
//! - ConfirmPill (separate WDA_EXCLUDEFROMCAPTURE popup; hover-pause, 0.5s settle guard,
//!   EVENT_TAG anti-self-click rejection, NO Return/Space acceptance — click or Esc only)
//! - SpeechBubble (type-on, blinking transcript cursor, Copy/Insert/Close controls)
//! - Full `x-draw` DrawOverlay (boxes, highlights, circles, ellipses, curved arrows,
//!   smooth strokes/pen/marker ink, numbered step badges, labels, note cards,
//!   markdown answer cards, SetWinEventHook window tracking)
//! - `WinOverlayBackend` implementing `voxis_client_core::backend::OverlayBackend`.

use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use voxis_client_core::backend::OverlayBackend;
use voxis_client_core::lines::{DrawCommand, DrawShape};
use voxis_client_core::plan::Mapping;
use voxis_client_core::protocol::{
    AxElement, ClockReport, ConfirmReply, ConfirmRequest, DrawEvent, InkDraw, LabelUpdated, LiveActivity, LiveState,
    LiveTranscript, SafetyEvent, SafetyOutcome, TaskUpdated,
};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow, GetCursorPos, GetMessageExtraInfo,
    GetWindowLongPtrW, GetWindowRect, IsIconic, IsWindow, IsWindowVisible, KillTimer, PostMessageW, RegisterClassW,
    SW_HIDE, SW_SHOWNOACTIVATE, SetTimer, SetWindowDisplayAffinity, SetWindowLongPtrW, SetWindowPos, ShowWindow,
    WDA_EXCLUDEFROMCAPTURE, WDA_NONE, WM_APP, WM_DESTROY, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
    WM_TIMER, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::{BOOL, w};

use super::draw::{
    self, AnswerBlock, BubbleStyle, BuddyModel, ConfirmSource, DrawBoard, DrawItem, DrawPlacement, Point2, Rect2,
};
use super::render::{
    D2DEngine, FRect, FontSpec, FontWeight, HitMap, IconKind, Painter, RenderSurface, TextAlign, clipboard_set_text,
};
use super::theme::{BuddyState, Palette, Rgba, buddy, buddy::CursorSpeed, font, radius};

pub const WM_APP_OVERLAY_WAKE: u32 = WM_APP + 42;
pub const WM_APP_WIN_TRACK: u32 = WM_APP + 43;
const TIMER_TICK_ID: usize = 1;
const EVENT_OBJECT_LOCATIONCHANGE: u32 = 0x800B;
const EVENT_OBJECT_DESTROY: u32 = 0x8001;
const EVENT_OBJECT_HIDE: u32 = 0x8003;
const WINEVENT_OUTOFCONTEXT: u32 = 0x0000;

#[derive(Debug, Clone)]
pub enum OverlayUiEvent {
    Label(LabelUpdated),
    Say(String),
    TaskUpdated(TaskUpdated),
    ClockReport(ClockReport),
    LiveState(LiveState),
    LiveTranscript(LiveTranscript),
    ConfirmRequest(ConfirmRequest),
    ConfirmReply(ConfirmReply),
    StopRequested,
    InsertAnswerRequested(String),
}

#[derive(Debug, Clone)]
pub struct MonitorRect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub scale: f32,
}

impl MonitorRect {
    pub fn bounds_dip(&self) -> Rect2 {
        Rect2::new(
            self.x as f64 / self.scale as f64,
            self.y as f64 / self.scale as f64,
            self.w as f64 / self.scale as f64,
            self.h as f64 / self.scale as f64,
        )
    }

    pub fn bounds_px(&self) -> Rect2 {
        Rect2::new(self.x as f64, self.y as f64, self.w as f64, self.h as f64)
    }
}

pub fn enumerate_monitors() -> Vec<MonitorRect> {
    unsafe extern "system" fn cb(hm: HMONITOR, _hdc: HDC, _rc: *mut RECT, lp: LPARAM) -> BOOL {
        let out = unsafe { &mut *(lp.0 as *mut Vec<MonitorRect>) };
        let mut mi = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if unsafe { GetMonitorInfoW(hm, &mut mi) }.as_bool() {
            let mut dx = 96u32;
            let mut dy = 96u32;
            let _ = unsafe { GetDpiForMonitor(hm, MDT_EFFECTIVE_DPI, &mut dx, &mut dy) };
            let scale = (dx as f32 / 96.0).max(1.0);
            let r = mi.rcMonitor;
            out.push(MonitorRect {
                x: r.left,
                y: r.top,
                w: (r.right - r.left).max(1),
                h: (r.bottom - r.top).max(1),
                scale,
            });
        }
        BOOL(1)
    }
    let mut list = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(cb),
            LPARAM(&mut list as *mut Vec<MonitorRect> as isize),
        );
    }
    if list.is_empty() {
        list.push(MonitorRect {
            x: 0,
            y: 0,
            w: 1920,
            h: 1080,
            scale: 1.0,
        });
    }
    list
}

pub fn cursor_pos_px() -> Point2 {
    let mut pt = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut pt);
    }
    Point2::new(pt.x as f64, pt.y as f64)
}

#[derive(Debug)]
pub struct OverlayShared {
    pub buddy: BuddyModel,
    pub board: DrawBoard,
    pub drawing_enabled: bool,
    pub drawings_visible: bool,
    pub let_model_see_voxis: bool,
    pub private_mode: bool,
    pub last_mapping: Option<Mapping>,
    pub window_origins: BTreeMap<isize, (i32, i32)>,
    pub ui_events: Vec<OverlayUiEvent>,
    pub start_instant: Instant,
    pub wake_hwnd: AtomicIsize,
    pub ui_wake_hwnd: AtomicIsize,
    pub confirm_pill_rect_px: Option<FRect>,
    pub label_pill_rect_px: Option<FRect>,
    pub bubble_rect_px: Option<FRect>,
    pub voice_live: bool,
    pub voice_listening: bool,
    pub voice_speaking: bool,
    pub voice_level: f32,
    pub voice_bar_rect_px: Option<FRect>,
    pub bubble_hits: HitMap,
    pub confirm_hits: HitMap,
    pub pill_hits: HitMap,
    pub draw_hits: HitMap,
}

impl Default for OverlayShared {
    fn default() -> Self {
        Self::new()
    }
}

impl OverlayShared {
    pub fn new() -> Self {
        OverlayShared {
            buddy: BuddyModel::new(cursor_pos_px()),
            board: DrawBoard::new(),
            drawing_enabled: true,
            drawings_visible: true,
            let_model_see_voxis: false,
            private_mode: false,
            last_mapping: None,
            window_origins: BTreeMap::new(),
            ui_events: Vec::new(),
            start_instant: Instant::now(),
            wake_hwnd: AtomicIsize::new(0),
            ui_wake_hwnd: AtomicIsize::new(0),
            confirm_pill_rect_px: None,
            label_pill_rect_px: None,
            bubble_rect_px: None,
            voice_live: false,
            voice_listening: false,
            voice_speaking: false,
            voice_level: 0.0,
            voice_bar_rect_px: None,
            bubble_hits: HitMap::default(),
            confirm_hits: HitMap::default(),
            pill_hits: HitMap::default(),
            draw_hits: HitMap::default(),
        }
    }

    pub fn now(&self) -> f64 {
        self.start_instant.elapsed().as_secs_f64()
    }

    pub fn wake_overlay(&self) {
        for raw in [
            self.wake_hwnd.load(Ordering::Relaxed),
            self.ui_wake_hwnd.load(Ordering::Relaxed),
        ] {
            if raw != 0 {
                let hwnd = HWND(raw as *mut std::ffi::c_void);
                unsafe {
                    let _ = PostMessageW(Some(hwnd), WM_APP_OVERLAY_WAKE, WPARAM(0), LPARAM(0));
                }
            }
        }
    }

    pub fn apply_settings(
        &mut self,
        show_buddy: bool,
        follow_cursor: bool,
        drawing_on: bool,
        drawings_visible: bool,
        let_model_see: bool,
        cursor_speed: CursorSpeed,
        reduce_motion: bool,
    ) {
        self.buddy.visible = show_buddy;
        self.buddy.follow_pointer = follow_cursor;
        self.buddy.cursor_speed = cursor_speed;
        self.buddy.reduce_motion = reduce_motion;
        self.drawing_enabled = drawing_on;
        self.board.set_paused(!drawing_on);
        self.drawings_visible = drawings_visible;
        self.let_model_see_voxis = let_model_see;
        self.wake_overlay();
    }
}

fn rest_anchor_px() -> Point2 {
    if let Some(m) = enumerate_monitors().first() {
        Point2::new((m.x + m.w) as f64 - 140.0, (m.y + m.h) as f64 - 68.0)
    } else {
        let p = cursor_pos_px();
        Point2::new(p.x + buddy::REST_OFFSET_X, p.y + buddy::REST_OFFSET_Y)
    }
}

fn fly_buddy_to(g: &mut OverlayShared, target: Point2, label: Option<&str>, t: f64) {
    if !g.buddy.follow_pointer && g.buddy.state == BuddyState::Idle && g.buddy.flight.is_none() {
        g.buddy.pose.tip = rest_anchor_px();
    }
    if let Some(lbl) = label {
        g.buddy.set_state(BuddyState::Working, Some(lbl.to_string()), t);
    } else if matches!(
        g.buddy.state,
        BuddyState::Idle | BuddyState::Listening | BuddyState::Done
    ) {
        g.buddy.set_state(BuddyState::Working, Some("Working".into()), t);
    }
    let dist = (target.x - g.buddy.pose.tip.x).hypot(target.y - g.buddy.pose.tip.y);
    if dist < 4.0 && g.buddy.flight.is_none() {
        g.buddy.ripple = Some((target, t));
        return;
    }
    g.buddy.fly_to(target, t);
    if let Some(f) = g.buddy.flight.as_mut() {
        f.duration = (f.duration * 0.35).clamp(0.22, 0.32);
    }
}

/// Thread-safe `OverlayBackend` passed into `voxis_client_core::Session`.
pub struct WinOverlayBackend {
    pub shared: Arc<Mutex<OverlayShared>>,
}

impl WinOverlayBackend {
    pub fn new(shared: Arc<Mutex<OverlayShared>>) -> Self {
        WinOverlayBackend { shared }
    }
}

impl OverlayBackend for WinOverlayBackend {
    fn supports_draw(&self) -> bool {
        self.shared.lock().map(|g| g.drawing_enabled).unwrap_or(true)
    }

    fn draw_visible(&self) -> bool {
        self.shared
            .lock()
            .map(|g| g.drawings_visible && g.drawing_enabled)
            .unwrap_or(false)
    }

    fn on_label(&mut self, label: &LabelUpdated) {
        if let Ok(mut g) = self.shared.lock() {
            let t = g.now();
            g.buddy.set_label(&label.label, label.detail.as_deref(), t);
            g.ui_events.push(OverlayUiEvent::Label(label.clone()));
            g.wake_overlay();
        }
    }

    fn on_say(&mut self, text: &str) {
        if let Ok(mut g) = self.shared.lock() {
            g.ui_events.push(OverlayUiEvent::Say(text.to_string()));
            g.wake_overlay();
        }
    }

    fn on_frame_mapping(&mut self, mapping: &Mapping) {
        if let Ok(mut g) = self.shared.lock() {
            g.last_mapping = Some(*mapping);
        }
    }

    fn on_safety_started(&mut self, ev: &SafetyEvent) {
        let Ok(mut g) = self.shared.lock() else {
            return;
        };
        if let Some(target) = &ev.target {
            let (gx, gy) = if let Some(m) = g.last_mapping
                && let Ok(pt) = m.to_global(target.x.round() as i64, target.y.round() as i64)
            {
                pt
            } else {
                (target.x, target.y)
            };
            let t = g.now();
            fly_buddy_to(&mut g, Point2::new(gx, gy), None, t);
            g.buddy.previewing = true;
            g.wake_overlay();
        }
    }

    fn on_safety_finished(&mut self, ev: &SafetyEvent) {
        let Ok(mut g) = self.shared.lock() else {
            return;
        };
        if ev.withdrawn == Some(true) || ev.outcome == Some(SafetyOutcome::Block) {
            let t = g.now();
            g.buddy.cancel_preview(cursor_pos_px(), t);
            g.wake_overlay();
        } else if ev.outcome == Some(SafetyOutcome::Allow) {
            g.buddy.previewing = false;
        }
    }

    fn on_target_action(&mut self, x: f64, y: f64) {
        let Ok(mut g) = self.shared.lock() else {
            return;
        };
        let t = g.now();
        g.buddy.previewing = false;
        let already_flying_there = g
            .buddy
            .flight
            .as_ref()
            .is_some_and(|f| (f.end.x - x).hypot(f.end.y - y) < 4.0 && !f.finished(t));
        if already_flying_there {
            if matches!(
                g.buddy.state,
                BuddyState::Idle | BuddyState::Listening | BuddyState::Done
            ) {
                g.buddy.set_state(BuddyState::Working, Some("Working".into()), t);
            }
        } else {
            fly_buddy_to(&mut g, Point2::new(x, y), None, t);
        }
        g.wake_overlay();
    }

    fn on_open_target(&mut self, target: &str) {
        let Ok(mut g) = self.shared.lock() else {
            return;
        };
        let t = g.now();
        let clean = target.trim();
        let label = if clean.is_empty() {
            "Opening...".to_string()
        } else {
            let full = format!("Opening {clean}");
            if full.chars().count() > 25 {
                let mut s: String = full.chars().take(25).collect();
                s.push_str("...");
                s
            } else {
                full
            }
        };
        let dest = if let Some(m) = g.last_mapping {
            Point2::new(m.region[0] + m.region[2] * 0.5, m.region[1] + m.region[3] * 0.5)
        } else if let Some(m) = enumerate_monitors().first() {
            Point2::new(m.x as f64 + m.w as f64 * 0.5, m.y as f64 + m.h as f64 * 0.5)
        } else {
            cursor_pos_px()
        };
        fly_buddy_to(&mut g, dest, Some(&label), t);
        g.buddy.ripple = Some((dest, t));
        g.wake_overlay();
    }

    fn on_draw_line(
        &mut self,
        cmd: &DrawCommand,
        element: Option<&AxElement>,
        mapping: Option<&Mapping>,
    ) -> Result<(), String> {
        let Ok(mut g) = self.shared.lock() else {
            return Ok(());
        };
        let t = g.now();
        if let Some(m) = mapping {
            g.last_mapping = Some(*m);
        }
        match cmd.shape {
            DrawShape::Clear => {
                g.board.clear(false);
                g.buddy.hold_until = None;
                g.buddy.trace_path = None;
                g.wake_overlay();
                return Ok(());
            }
            DrawShape::Erase => {
                if let Some(name) = &cmd.id {
                    g.board.erase_name(name);
                } else if cmd.nums.len() == 4
                    && let Some(m) = mapping
                    && let Some(pl) = draw::place_draw(cmd, Some(m), None, None)
                {
                    g.board.erase_touching(pl.rect);
                }
                g.wake_overlay();
                return Ok(());
            }
            _ => {}
        }

        let el_rect = element.and_then(|e| {
            let m = mapping?;
            let (gx, gy) = m.to_global(e.x, e.y).ok()?;
            let sx = m.region[2] / m.frame[0].max(1) as f64;
            let sy = m.region[3] / m.frame[1].max(1) as f64;
            Some(Rect2::new(
                gx,
                gy,
                (e.w as f64 * sx).max(4.0),
                (e.h as f64 * sy).max(4.0),
            ))
        });

        let bounds = mapping.map(|m| Rect2::new(m.region[0], m.region[1], m.region[2], m.region[3]));
        let place = draw::place_draw(cmd, mapping, el_rect, bounds).unwrap_or_else(|| {
            let ptr = cursor_pos_px();
            DrawPlacement {
                rect: Rect2::new(ptr.x, ptr.y, 1.0, 1.0),
                points: Vec::new(),
                anchor: ptr,
            }
        });

        let draw_time = if cmd.shape.is_ink() && !g.buddy.reduce_motion {
            let spd = cmd.speed.unwrap_or(700) as f64;
            draw::polyline_duration(&place.points, spd)
        } else {
            0.0
        };

        if cmd.shape.is_ink() && !place.points.is_empty() {
            g.buddy.trace(place.points.clone(), draw_time, t);
        }

        // Bind shape to foreground non-self window under its anchor so window move tracks it
        let target_hwnd = window_under_point(place.anchor);
        if let Some(hw) = target_hwnd
            && let Some((ox, oy)) = window_origin(hw)
        {
            g.window_origins.entry(hw).or_insert((ox, oy));
        }

        let id = g.board.alloc_id();
        let mut item = DrawItem::new(id, cmd.clone(), place, t, buddy::GUIDE_INK_SECS, draw_time, target_hwnd);
        if let Some(el) = element {
            item.on_element = true;
            item.element = Some(el.clone());
        }
        g.board.add(item)?;
        g.wake_overlay();
        Ok(())
    }

    fn on_ink_draw(&mut self, ink: &InkDraw) {
        if let Ok(mut g) = self.shared.lock() {
            let t = g.now();
            let mapping = g.last_mapping;
            g.board.add_legacy_ink(ink, t, mapping.as_ref());
            g.wake_overlay();
        }
    }

    fn on_clock_report(&mut self, report: &ClockReport) {
        if let Ok(mut g) = self.shared.lock() {
            g.ui_events.push(OverlayUiEvent::ClockReport(report.clone()));
        }
    }

    fn on_task_updated(&mut self, task: &TaskUpdated) {
        if let Ok(mut g) = self.shared.lock() {
            let t = g.now();
            match task.state.as_str() {
                "active" => {
                    if g.buddy.state != BuddyState::Waiting {
                        g.buddy.set_state(BuddyState::Working, Some("Working".into()), t);
                    }
                }
                "done" => g.buddy.set_state(BuddyState::Done, Some("Done".into()), t),
                "stopped" | "cancelled" => g.buddy.set_state(BuddyState::Idle, Some(String::new()), t),
                "error" | "failed" => g.buddy.set_state(BuddyState::Error, Some("Error".into()), t),
                _ => {}
            }
            g.ui_events.push(OverlayUiEvent::TaskUpdated(task.clone()));
            g.wake_overlay();
        }
    }

    fn on_live_state(&mut self, state: &LiveState) {
        if let Ok(mut g) = self.shared.lock() {
            let t = g.now();
            g.voice_live = state.on;
            if !state.on {
                g.voice_listening = false;
                g.voice_speaking = false;
                g.voice_level = 0.0;
                g.buddy.set_state(BuddyState::Idle, Some(String::new()), t);
                g.buddy.bubble = None;
                g.buddy.flight = None;
                g.buddy.ripple = None;
            } else {
                g.buddy.set_state(BuddyState::Listening, Some("Listening".into()), t);
            }
            g.ui_events.push(OverlayUiEvent::LiveState(state.clone()));
            g.wake_overlay();
        }
    }

    fn on_live_transcript(&mut self, transcript: &LiveTranscript) {
        if let Ok(mut g) = self.shared.lock() {
            g.ui_events.push(OverlayUiEvent::LiveTranscript(transcript.clone()));
            g.wake_overlay();
        }
    }

    fn on_live_activity(&mut self, activity: &LiveActivity) {
        if let Ok(mut g) = self.shared.lock() {
            let t = g.now();
            match activity.who {
                voxis_client_core::protocol::Speaker::User => {
                    g.voice_listening = activity.active;
                }
                voxis_client_core::protocol::Speaker::Agent => {
                    g.voice_speaking = activity.active && activity.interrupted != Some(true);
                }
            }
            if activity.active {
                g.buddy.set_state(BuddyState::Listening, Some("Listening".into()), t);
            }
            g.wake_overlay();
        }
    }

    fn clear_drawings(&mut self, by_user: bool) {
        if let Ok(mut g) = self.shared.lock() {
            g.board.clear(by_user);
            g.buddy.hold_until = None;
            g.buddy.trace_path = None;
            g.wake_overlay();
        }
    }

    fn request_confirm(&mut self, req: &ConfirmRequest) -> bool {
        if let Ok(mut g) = self.shared.lock() {
            let t = g.now();
            g.buddy
                .request_confirm(&req.confirm_id, &req.summary, req.countdown_s, t);
            g.ui_events.push(OverlayUiEvent::ConfirmRequest(req.clone()));
            g.wake_overlay();
            true
        } else {
            false
        }
    }

    fn poll_confirm_replies(&mut self) -> Vec<ConfirmReply> {
        let Ok(mut g) = self.shared.lock() else {
            return Vec::new();
        };
        if g.buddy.confirm_replies.is_empty() {
            return Vec::new();
        }
        let drained: Vec<_> = std::mem::take(&mut g.buddy.confirm_replies);
        let replies: Vec<ConfirmReply> = drained
            .into_iter()
            .map(|(confirm_id, approved)| {
                let r = ConfirmReply { confirm_id, approved };
                g.ui_events.push(OverlayUiEvent::ConfirmReply(r.clone()));
                r
            })
            .collect();
        replies
    }

    fn poll_draw_events(&mut self) -> Vec<DrawEvent> {
        let Ok(mut g) = self.shared.lock() else {
            return Vec::new();
        };
        std::mem::take(&mut g.board.pending_events)
    }
}

fn window_under_point(pt: Point2) -> Option<isize> {
    let self_pid = std::process::id();
    for rw in crate::winlist::window_infos(&crate::win::probe::raw_windows(), &crate::win::probe::start_time) {
        let (hw, info) = rw;
        if info.owner.pid == self_pid || !info.on_screen {
            continue;
        }
        let r = Rect2::new(info.rect[0], info.rect[1], info.rect[2], info.rect[3]);
        if r.contains(pt) {
            return Some(hw);
        }
    }
    None
}

fn window_origin(raw_hwnd: isize) -> Option<(i32, i32)> {
    let hw = HWND(raw_hwnd as *mut std::ffi::c_void);
    unsafe {
        if !IsWindow(Some(hw)).as_bool() || !IsWindowVisible(hw).as_bool() || IsIconic(hw).as_bool() {
            return None;
        }
        let mut r = RECT::default();
        if GetWindowRect(hw, &mut r).is_ok() {
            Some((r.left, r.top))
        } else {
            None
        }
    }
}

// ============================================================================
// Pure Direct2D Drawing Functions (shared by Live Overlay & `--self-test`/`--shot`)
// ============================================================================

pub fn paint_draw_board(
    p: &Painter<'_>,
    pal: &Palette,
    board: &DrawBoard,
    hits: &mut HitMap,
    bounds_px: Rect2,
    scale: f32,
    time: f64,
    pointer_px: Point2,
    reduce_motion: bool,
) {
    hits.clear();
    let ox = bounds_px.x as f32;
    let oy = bounds_px.y as f32;
    let to_dip_x = |gx: f64| (gx as f32 - ox) / scale;
    let to_dip_y = |gy: f64| (gy as f32 - oy) / scale;

    for item in &board.items {
        let alpha = item.opacity(time);
        if alpha <= 0.001 || item.is_card() {
            continue;
        }
        let k = item.progress(time, reduce_motion);
        let base_color = item.color(pal.accent);
        let color = base_color.with_alpha(alpha as f32);
        let lw = (item.line_width() as f32).max(1.0);
        let pl = &item.place;

        match item.spec.shape {
            DrawShape::Box | DrawShape::Highlight => {
                let r = FRect::new(
                    to_dip_x(pl.rect.x),
                    to_dip_y(pl.rect.y),
                    (pl.rect.w as f32 / scale).max(4.0),
                    (pl.rect.h as f32 / scale).max(4.0),
                );
                let rad = (r.w.min(r.h) / 3.0).min(8.0);
                // Spotlight / highlight fill
                if k >= 0.9 {
                    let fill_a = if item.spec.shape == DrawShape::Highlight {
                        0.16 * alpha as f32
                    } else {
                        0.08 * alpha as f32
                    };
                    p.fill_rounded_rect(r, rad, base_color.with_alpha(fill_a));
                }
                p.stroke_rounded_rect(r, rad, Rgba::hex_alpha(0x000000, 0.25 * alpha as f32), lw + 2.5);
                p.stroke_rounded_rect(r, rad, color, lw);
                if let Some(lbl) = &item.spec.text
                    && !lbl.is_empty()
                    && k > 0.6
                {
                    paint_pill_label(
                        p,
                        lbl,
                        r.x + r.w * 0.5,
                        r.y + r.h + 10.0,
                        base_color.with_alpha((alpha * ((k - 0.6) / 0.4).min(1.0)) as f32),
                        bounds_px.w as f32 / scale,
                    );
                }
            }
            DrawShape::Circle | DrawShape::Ellipse => {
                let rx = ((pl.rect.w * 0.5) as f32 / scale).max(4.0);
                let ry = ((pl.rect.h * 0.5) as f32 / scale).max(4.0);
                let cx = to_dip_x(pl.rect.mid_x());
                let cy = to_dip_y(pl.rect.mid_y());
                p.stroke_ellipse(cx, cy, rx, ry, Rgba::hex_alpha(0x000000, 0.25 * alpha as f32), lw + 2.5);
                p.stroke_ellipse(cx, cy, rx, ry, color, lw);
                if let Some(lbl) = &item.spec.text
                    && !lbl.is_empty()
                    && k > 0.6
                {
                    paint_pill_label(p, lbl, cx, cy + ry + 10.0, color, bounds_px.w as f32 / scale);
                }
            }
            DrawShape::Line => {
                if pl.points.len() >= 2 {
                    let a = pl.points[0];
                    let b = pl.points[1];
                    let cur = Point2::new(
                        to_dip_x(a.x + (b.x - a.x) * k) as f64,
                        to_dip_y(a.y + (b.y - a.y) * k) as f64,
                    );
                    p.draw_line(
                        to_dip_x(a.x),
                        to_dip_y(a.y),
                        cur.x as f32,
                        cur.y as f32,
                        color,
                        lw,
                        true,
                    );
                }
            }
            DrawShape::Arrow => {
                if pl.points.len() >= 2 {
                    let a = Point2::new(to_dip_x(pl.points[0].x) as f64, to_dip_y(pl.points[0].y) as f64);
                    let b = Point2::new(to_dip_x(pl.points[1].x) as f64, to_dip_y(pl.points[1].y) as f64);
                    let ctrl = draw::arrow_control(a, b, item.spec.straight);
                    if let Some(c) = ctrl {
                        p.draw_quad_curve(a, c, b, Rgba::hex_alpha(0x000000, 0.26 * alpha as f32), lw + 2.5);
                        p.draw_quad_curve(a, c, b, color, lw);
                    } else {
                        p.draw_line(a.x as f32, a.y as f32, b.x as f32, b.y as f32, color, lw, true);
                    }
                    let ang = draw::head_angle(a, b, ctrl);
                    let (hl, hr) = draw::head_corners(b, ang, 11.0 + lw as f64 * 1.6);
                    p.fill_triangle(
                        b,
                        hl,
                        hr,
                        color,
                        Some((Rgba::hex_alpha(0x000000, 0.28 * alpha as f32), 2.0)),
                    );
                    if let Some(lbl) = &item.spec.text
                        && !lbl.is_empty()
                    {
                        paint_pill_label(
                            p,
                            lbl,
                            a.x as f32,
                            (a.y - 26.0) as f32,
                            color,
                            bounds_px.w as f32 / scale,
                        );
                    }
                }
            }
            DrawShape::Stroke | DrawShape::Pen | DrawShape::Marker => {
                let dip_pts: Vec<Point2> = pl
                    .points
                    .iter()
                    .map(|pt| Point2::new(to_dip_x(pt.x) as f64, to_dip_y(pt.y) as f64))
                    .collect();
                let count = ((dip_pts.len() as f64) * k).ceil().max(2.0) as usize;
                let slice = &dip_pts[..count.min(dip_pts.len())];
                if item.spec.shape == DrawShape::Marker {
                    p.draw_smooth_curve(slice, base_color.with_alpha(0.38 * alpha as f32), lw);
                } else {
                    p.draw_smooth_curve(slice, Rgba::hex_alpha(0x000000, 0.25 * alpha as f32), lw + 2.5);
                    p.draw_smooth_curve(slice, color, lw);
                }
            }
            DrawShape::Step => {
                let cx = to_dip_x(pl.anchor.x);
                let cy = to_dip_y(pl.anchor.y);
                let s = if reduce_motion {
                    1.0f32
                } else if k < 0.7 {
                    (0.6 + 0.48 * k / 0.7) as f32
                } else {
                    (1.08 - 0.08 * (k - 0.7) / 0.3) as f32
                };
                let r = 13.0 * s;
                p.fill_circle(cx, cy + 2.0, r, Rgba::hex_alpha(0x000000, 0.28 * alpha as f32));
                p.fill_circle(cx, cy, r, color);
                p.stroke_circle(cx, cy, r, Rgba::hex_alpha(0xFFFFFF, alpha as f32), 2.0);
                let n_str = format!("{}", item.spec.step.unwrap_or(1));
                p.draw_text(
                    &n_str,
                    FRect::new(cx - r, cy - r, r * 2.0, r * 2.0),
                    FontSpec::ui(13.0 * s, FontWeight::Bold),
                    Rgba::hex_alpha(0xFFFFFF, alpha as f32),
                    TextAlign::Center,
                    true,
                    false,
                );
                if let Some(lbl) = &item.spec.text
                    && !lbl.is_empty()
                    && k > 0.5
                {
                    paint_pill_label(p, lbl, cx + r + 70.0, cy - 11.0, color, bounds_px.w as f32 / scale);
                }
            }
            DrawShape::Label => {
                if let Some(lbl) = &item.spec.text {
                    paint_pill_label(
                        p,
                        lbl,
                        to_dip_x(pl.anchor.x),
                        to_dip_y(pl.anchor.y),
                        color,
                        bounds_px.w as f32 / scale,
                    );
                }
            }
            DrawShape::Text => {
                if let Some(txt) = &item.spec.text {
                    let tx = to_dip_x(pl.anchor.x);
                    let ty = to_dip_y(pl.anchor.y);
                    p.draw_drop_mark(tx, ty - 7.0, 14.0, BuddyState::Idle, pal, 0.9);
                    p.draw_text_exact(
                        txt,
                        tx + 18.0,
                        ty - 9.0,
                        320.0,
                        FontSpec::ui(15.0, FontWeight::Semibold),
                        color,
                    );
                }
            }
            _ => {}
        }
    }

    // Cards & Answer cards
    for item in &board.items {
        if !item.is_card() {
            continue;
        }
        let alpha = item.opacity(time) as f32;
        if alpha <= 0.001 {
            continue;
        }
        let accent = item.color(pal.accent).with_alpha(alpha);
        let text = item.spec.text.as_deref().unwrap_or("");
        let dip_bounds = Rect2::new(0.0, 0.0, bounds_px.w / scale as f64, bounds_px.h / scale as f64);
        let target_dip = if item.spec.nums.is_empty() && item.spec.element.is_none() {
            None
        } else {
            Some(Rect2::new(
                to_dip_x(item.place.rect.x) as f64,
                to_dip_y(item.place.rect.y) as f64,
                (item.place.rect.w as f32 / scale) as f64,
                (item.place.rect.h as f32 / scale) as f64,
            ))
        };
        let is_answer = item.spec.shape == DrawShape::Answer;
        let card_w = if is_answer { 380.0 } else { 260.0 };
        let (_, measured_h) = p.engine.measure_text(
            text,
            FontSpec::ui(if is_answer { 13.0 } else { 12.5 }, FontWeight::Regular),
            card_w - 28.0,
            true,
        );
        let card_h = (measured_h + if is_answer { 70.0 } else { 46.0 }).min(420.0) as f64;
        let placed = draw::place_card((card_w as f64, card_h), target_dip, dip_bounds, 16.0, 24.0);
        let cr = FRect::new(placed.x as f32, placed.y as f32, placed.w as f32, placed.h as f32);

        if let Some(t_r) = target_dip {
            let from = draw::edge_point(
                placed,
                Point2::new(t_r.mid_x(), t_r.mid_y()),
                Point2::new(placed.mid_x(), placed.mid_y()),
            );
            let to = draw::edge_point(t_r.expand_by(4.0, 4.0), from, Point2::new(t_r.mid_x(), t_r.mid_y()));
            p.draw_dashed_line(
                from.x as f32,
                from.y as f32,
                to.x as f32,
                to.y as f32,
                accent.with_alpha(0.8),
                1.5,
                &[4.0, 4.0],
            );
            p.fill_circle(to.x as f32, to.y as f32, 3.0, accent);
        }

        // Shadow + card surface
        p.fill_rounded_rect(
            FRect::new(cr.x, cr.y + 4.0, cr.w, cr.h),
            radius::CARD,
            Rgba::hex_alpha(0x000000, 0.16 * alpha),
        );
        p.fill_rounded_rect(cr, radius::CARD, pal.surface.with_alpha(alpha));
        p.stroke_rounded_rect(cr, radius::CARD, pal.hairline_strong.with_alpha(alpha), 1.0);

        if !is_answer {
            p.fill_rounded_rect(FRect::new(cr.x + 4.0, cr.y + 8.0, 3.0, cr.h - 16.0), 1.5, accent);
        }
        p.draw_icon(IconKind::Chat, FRect::new(cr.x + 14.0, cr.y + 11.0, 12.0, 12.0), accent);
        p.draw_text(
            "Voxis",
            FRect::new(cr.x + 31.0, cr.y + 9.0, 120.0, 16.0),
            FontSpec::ui(font::CAPTION, FontWeight::Medium),
            pal.ink_muted.with_alpha(alpha),
            TextAlign::Leading,
            true,
            false,
        );

        if is_answer {
            let copy_r = FRect::new(cr.x + cr.w - 86.0, cr.y + 8.0, 52.0, 22.0);
            p.fill_rounded_rect(copy_r, 11.0, pal.ink.with_alpha(0.08 * alpha));
            p.draw_text(
                "Copy",
                copy_r,
                FontSpec::ui(font::CAPTION, FontWeight::Medium),
                pal.ink_muted.with_alpha(alpha),
                TextAlign::Center,
                true,
                false,
            );
            hits.push("draw_copy", item.id.clone(), copy_r);

            let close_r = FRect::new(cr.x + cr.w - 28.0, cr.y + 8.0, 20.0, 20.0);
            p.fill_circle(
                close_r.x + 10.0,
                close_r.y + 10.0,
                10.0,
                pal.ink.with_alpha(0.08 * alpha),
            );
            p.draw_icon(
                IconKind::Close,
                close_r.inset(4.0, 4.0),
                pal.ink_muted.with_alpha(alpha),
            );
            hits.push("draw_close", item.id.clone(), close_r);

            let mut cy = cr.y + 34.0;
            for block in AnswerBlock::parse(text) {
                if cy >= cr.y + cr.h - 16.0 {
                    break;
                }
                match block {
                    AnswerBlock::Heading { level, text: htxt } => {
                        let spec = FontSpec::ui(if level == 1 { 15.0 } else { 13.5 }, FontWeight::Semibold);
                        let (_, bh) = p.engine.measure_text(&htxt, spec, cr.w - 28.0, true);
                        p.draw_text_exact(&htxt, cr.x + 14.0, cy, cr.w - 28.0, spec, pal.ink.with_alpha(alpha));
                        cy += bh + 6.0;
                    }
                    AnswerBlock::Paragraph(ptxt) => {
                        let spec = FontSpec::ui(13.0, FontWeight::Regular);
                        let (_, bh) = p.engine.measure_text(&ptxt, spec, cr.w - 28.0, true);
                        p.draw_text_exact(&ptxt, cr.x + 14.0, cy, cr.w - 28.0, spec, pal.ink.with_alpha(alpha));
                        cy += bh + 6.0;
                    }
                    AnswerBlock::Bullet(btxt) => {
                        p.fill_circle(cr.x + 18.0, cy + 8.0, 2.5, accent);
                        let spec = FontSpec::ui(13.0, FontWeight::Regular);
                        let (_, bh) = p.engine.measure_text(&btxt, spec, cr.w - 40.0, true);
                        p.draw_text_exact(&btxt, cr.x + 26.0, cy, cr.w - 40.0, spec, pal.ink.with_alpha(alpha));
                        cy += bh + 6.0;
                    }
                    AnswerBlock::Numbered { n, text: ntxt } => {
                        p.fill_circle(cr.x + 22.0, cy + 8.5, 8.5, accent);
                        p.draw_text(
                            &n.to_string(),
                            FRect::new(cr.x + 13.5, cy, 17.0, 17.0),
                            FontSpec::ui(11.0, FontWeight::Bold),
                            Rgba::hex_alpha(0xFFFFFF, alpha),
                            TextAlign::Center,
                            true,
                            false,
                        );
                        let spec = FontSpec::ui(13.0, FontWeight::Regular);
                        let (_, bh) = p.engine.measure_text(&ntxt, spec, cr.w - 48.0, true);
                        p.draw_text_exact(&ntxt, cr.x + 36.0, cy, cr.w - 48.0, spec, pal.ink.with_alpha(alpha));
                        cy += bh + 6.0;
                    }
                    AnswerBlock::Code(ctxt) => {
                        let spec = FontSpec::mono(11.0, FontWeight::Regular);
                        let (_, bh) = p.engine.measure_text(&ctxt, spec, cr.w - 44.0, true);
                        p.fill_rounded_rect(
                            FRect::new(cr.x + 14.0, cy, cr.w - 28.0, bh + 12.0),
                            6.0,
                            pal.canvas.with_alpha(alpha),
                        );
                        p.draw_text_exact(
                            &ctxt,
                            cr.x + 22.0,
                            cy + 6.0,
                            cr.w - 44.0,
                            spec,
                            pal.ink.with_alpha(alpha),
                        );
                        cy += bh + 18.0;
                    }
                    AnswerBlock::Rule => {
                        p.draw_line(
                            cr.x + 14.0,
                            cy + 4.0,
                            cr.x + cr.w - 14.0,
                            cy + 4.0,
                            pal.hairline.with_alpha(alpha),
                            1.0,
                            false,
                        );
                        cy += 10.0;
                    }
                }
            }
        } else {
            p.draw_text_exact(
                text,
                cr.x + 14.0,
                cr.y + 30.0,
                cr.w - 28.0,
                FontSpec::ui(12.5, FontWeight::Regular),
                pal.ink.with_alpha(alpha),
            );
        }
        hits.push("draw_card", item.id.clone(), cr);
    }
    let _ = pointer_px;
}

fn paint_pill_label(p: &Painter<'_>, text: &str, cx: f32, top_y: f32, color: Rgba, max_screen_w: f32) {
    if text.is_empty() {
        return;
    }
    let spec = FontSpec::ui(12.5, FontWeight::Semibold);
    let (tw, th) = p.engine.measure_text(text, spec, 280.0, true);
    let w = tw + 36.0;
    let h = (th + 8.0).max(22.0);
    let x = (cx - w * 0.5).clamp(8.0, (max_screen_w - w - 8.0).max(8.0));
    let r = FRect::new(x, top_y, w, h);
    p.fill_rounded_rect(
        FRect::new(r.x, r.y + 2.0, r.w, r.h),
        h * 0.5,
        Rgba::hex_alpha(0x000000, 0.25),
    );
    p.fill_rounded_rect(r, h * 0.5, color);
    p.stroke_rounded_rect(r, h * 0.5, Rgba::hex_alpha(0xFFFFFF, 0.85), 1.0);

    // Voxis "F" disc mark so drawn words never spoof system UI
    p.fill_circle(r.x + 14.0, r.y + h * 0.5, 7.0, Rgba::hex(0xFFFFFF));
    p.draw_text(
        "F",
        FRect::new(r.x + 7.0, r.y + h * 0.5 - 7.0, 14.0, 14.0),
        FontSpec::ui(9.5, FontWeight::Bold),
        color,
        TextAlign::Center,
        true,
        false,
    );
    p.draw_text(
        text,
        FRect::new(r.x + 25.0, r.y + 4.0, tw + 4.0, h - 8.0),
        spec,
        Rgba::hex(0xFFFFFF),
        TextAlign::Leading,
        true,
        false,
    );
}

pub fn paint_buddy_surface(p: &Painter<'_>, pal: &Palette, shared: &mut OverlayShared, bounds_px: Rect2, scale: f32) {
    let time = shared.buddy.pose.time;
    let ox = bounds_px.x as f32;
    let oy = bounds_px.y as f32;
    let to_dip_x = |gx: f64| (gx as f32 - ox) / scale;
    let to_dip_y = |gy: f64| (gy as f32 - oy) / scale;
    let view_w = bounds_px.w as f32 / scale;
    let view_h = bounds_px.h as f32 / scale;

    shared.pill_hits.clear();
    shared.bubble_hits.clear();
    shared.label_pill_rect_px = None;
    shared.bubble_rect_px = None;

    // Trail dots
    if !shared.buddy.reduce_motion {
        for dot in &shared.buddy.pose.trail {
            p.fill_circle(
                to_dip_x(dot.point.x),
                to_dip_y(dot.point.y),
                (dot.size * 0.5) as f32,
                pal.accent.with_alpha(dot.alpha as f32),
            );
        }
    }

    // Click ripple
    if let Some((rp, rt)) = shared.buddy.ripple {
        let k = ((time - rt) / 0.6).clamp(0.0, 1.0) as f32;
        p.stroke_circle(
            to_dip_x(rp.x),
            to_dip_y(rp.y),
            5.0 + 16.0 * k,
            pal.accent.with_alpha(0.7 * (1.0 - k)),
            2.0,
        );
    }

    let tip_x = to_dip_x(shared.buddy.pose.tip.x);
    let tip_y = to_dip_y(shared.buddy.pose.tip.y);
    if !shared.buddy.visible || tip_x < -80.0 || tip_x > view_w + 80.0 || tip_y < -80.0 || tip_y > view_h + 80.0 {
        return;
    }

    let center_x = tip_x + buddy::TIP_TO_CENTER_X as f32;
    let center_y = tip_y + buddy::TIP_TO_CENTER_Y as f32;

    // Done burst
    if let Some(bs) = shared.buddy.burst_start
        && time - bs < 0.6
    {
        let k = ((time - bs) / 0.6) as f32;
        p.stroke_circle(
            center_x,
            center_y,
            11.0 * (0.6 + 1.6 * k),
            pal.live.with_alpha(0.5 * (1.0 - k)),
            2.0,
        );
    }

    let size =
        (buddy::SIZE as f32) * (shared.buddy.pose.scale as f32) * (1.0 + 0.035 * shared.buddy.pose.breath as f32);
    let bx = tip_x - 3.0 + (shared.buddy.pose.shake as f32);
    let by = tip_y - 3.0 - 1.5 * (shared.buddy.pose.breath as f32);
    p.draw_drop_mark(bx, by, size, shared.buddy.state, pal, 0.95);

    // LabelPill (when NOT confirming)
    if shared.buddy.confirm.is_none() && shared.buddy.state != BuddyState::Idle && !shared.buddy.label_text.is_empty() {
        let spec = FontSpec::ui(font::LABEL, FontWeight::Semibold);
        let (tw, _) = p.engine.measure_text(&shared.buddy.label_text, spec, 220.0, false);
        let pw = tw + 46.0;
        let ph = 26.0f32;
        let px = (center_x - pw * 0.5).clamp(8.0, (view_w - pw - 8.0).max(8.0));
        let py = (center_y + buddy::PILL_GAP as f32 + 2.0).clamp(8.0, (view_h - ph - 8.0).max(8.0));
        let pr = FRect::new(px, py, pw, ph);

        p.fill_rounded_rect(
            FRect::new(pr.x, pr.y + 4.0, pr.w, pr.h),
            ph * 0.5,
            Rgba::hex_alpha(0x000000, 0.16),
        );
        p.fill_rounded_rect(pr, ph * 0.5, pal.surface.with_alpha(0.95));
        p.stroke_rounded_rect(pr, ph * 0.5, pal.hairline_strong, 1.0);
        p.fill_circle(pr.x + 13.0, pr.y + ph * 0.5, 3.0, shared.buddy.state.dot_color(pal));
        p.draw_text(
            &shared.buddy.label_text,
            FRect::new(pr.x + 22.0, pr.y, tw + 4.0, ph),
            spec,
            pal.ink,
            TextAlign::Leading,
            true,
            false,
        );
        let stop_r = FRect::new(pr.x + pw - 22.0, pr.y + 4.0, 18.0, 18.0);
        p.fill_circle(stop_r.x + 9.0, stop_r.y + 9.0, 9.0, pal.ink.with_alpha(0.10));
        p.fill_rounded_rect(FRect::new(stop_r.x + 5.5, stop_r.y + 5.5, 7.0, 7.0), 1.5, pal.ink);
        shared.pill_hits.push("pill_stop", "", stop_r);
        shared.label_pill_rect_px = Some(FRect::new(
            ox + pr.x * scale,
            oy + pr.y * scale,
            pr.w * scale,
            pr.h * scale,
        ));
    }
}

pub const VOICE_BAR_W: f32 = 540.0;
pub const VOICE_BAR_H: f32 = 74.0;
pub const VOICE_BAR_PAD: f32 = 8.0;
pub const VOICE_BAR_COUNT: usize = 64;

fn lerp_u8(a: u8, b: u8, t: f32) -> u8 {
    (a as f32 + (b as f32 - a as f32) * t).clamp(0.0, 255.0) as u8
}

fn lerp_rgba(a: Rgba, b: Rgba, t: f32) -> Rgba {
    let t = t.clamp(0.0, 1.0);
    Rgba {
        r: lerp_u8(a.r, b.r, t),
        g: lerp_u8(a.g, b.g, t),
        b: lerp_u8(a.b, b.b, t),
        a: lerp_u8(a.a, b.a, t),
    }
}

/// Samples the cyan -> sky -> white-blue -> violet -> royal-blue spectrum along `u` in `0..=1`.
fn wave_color(u: f32, shift: f32) -> Rgba {
    let stops: [(f32, Rgba); 6] = [
        (0.00, Rgba::hex_alpha(0x0284C7, 0.0)),
        (0.22, Rgba::hex_alpha(0x06B6D4, 0.95)),
        ((0.41 + shift).clamp(0.32, 0.46), Rgba::hex_alpha(0x38BDF8, 1.0)),
        ((0.50 + shift).clamp(0.45, 0.55), Rgba::hex_alpha(0xEEF6FF, 1.0)),
        ((0.61 + shift).clamp(0.54, 0.69), Rgba::hex_alpha(0xA855F7, 1.0)),
        (1.00, Rgba::hex_alpha(0x2563EB, 0.0)),
    ];
    let x = u.clamp(0.0, 1.0);
    for w in stops.windows(2) {
        let (p0, c0) = w[0];
        let (p1, c1) = w[1];
        if x <= p1 {
            let t = if (p1 - p0).abs() < 1e-4 {
                0.0
            } else {
                (x - p0) / (p1 - p0)
            };
            return lerp_rgba(c0, c1, t);
        }
    }
    stops[stops.len() - 1].1
}

/// Computes upward crest displacements (`0.0..=1.0`) across `VOICE_BAR_COUNT` samples
/// for the transparent bottom-center Gemini-style glowing horizon wave.
pub fn voice_bar_heights(
    time: f64,
    listening: bool,
    speaking: bool,
    level: f32,
    reduce_motion: bool,
) -> [f32; VOICE_BAR_COUNT] {
    let lv = level.clamp(0.0, 1.0);
    let mut out = [0.0f32; VOICE_BAR_COUNT];
    let drift = if reduce_motion {
        0.0
    } else if speaking {
        (time * 2.4).sin() as f32 * 0.045
    } else if listening {
        (time * 1.6).sin() as f32 * 0.025
    } else {
        (time * 0.9).sin() as f32 * 0.012
    };
    let amp = if reduce_motion {
        0.42
    } else if speaking {
        let pulse = (time * 6.8).sin() as f32 * 0.5 + 0.5;
        let pulse2 = (time * 3.7).cos() as f32 * 0.5 + 0.5;
        0.54 + pulse * 0.28 + pulse2 * 0.16
    } else if listening {
        let breathe = (time * 3.4).sin() as f32 * 0.5 + 0.5;
        0.30 + lv * 0.58 + breathe * 0.10
    } else {
        let breathe = (time * 2.1).sin() as f32 * 0.5 + 0.5;
        0.16 + breathe * 0.12 + lv * 0.30
    };
    let center = 0.5 + drift;
    for (i, h) in out.iter_mut().enumerate() {
        let u = i as f32 / (VOICE_BAR_COUNT - 1) as f32;
        let d = (u - center) / 0.095;
        let bell = (-d * d).exp();
        let ripple = if reduce_motion || !speaking {
            0.0
        } else {
            let side = (-((u - center) / 0.22).powi(2)).exp();
            ((u * 18.0 - time as f32 * 7.5).sin() * 0.08 * side).max(-bell * 0.35)
        };
        *h = ((bell * amp) + ripple).clamp(0.0, 1.0);
    }
    out
}

/// Paints the transparent bottom-center Gemini-style glowing cyan-to-violet wave line
/// with multi-pass bloom and zero background box or text.
pub fn paint_voice_bar(
    p: &Painter<'_>,
    surface_w: f32,
    surface_h: f32,
    time: f64,
    listening: bool,
    speaking: bool,
    level: f32,
    reduce_motion: bool,
) {
    let span = (surface_w - VOICE_BAR_PAD * 2.0).max(40.0);
    let start_x = (surface_w - span) * 0.5;
    let base_y = surface_h - VOICE_BAR_PAD - 14.0;
    let max_rise = (VOICE_BAR_H - 28.0).max(16.0);
    let shift = if reduce_motion {
        0.0
    } else {
        (time * 1.1).sin() as f32 * 0.028
    };
    let intensity = if speaking {
        1.0
    } else if listening {
        0.88 + level.clamp(0.0, 1.0) * 0.12
    } else {
        0.72
    };

    let heights = voice_bar_heights(time, listening, speaking, level, reduce_motion);
    let mut pts = [(0.0f32, 0.0f32, 0.0f32); VOICE_BAR_COUNT];
    for (i, &h) in heights.iter().enumerate() {
        let u = i as f32 / (VOICE_BAR_COUNT - 1) as f32;
        pts[i] = (start_x + u * span, base_y - h * max_rise, u);
    }

    // Soft atmospheric reflection glow beneath the crest (cyan left, violet right)
    let cx = surface_w * 0.5;
    let glow_r = 95.0 + intensity * 35.0;
    p.fill_ellipse(
        cx - 28.0,
        base_y - 2.0,
        glow_r * 0.85,
        16.0,
        Rgba::hex_alpha(0x06B6D4, 0.07 * intensity),
    );
    p.fill_ellipse(
        cx + 28.0,
        base_y - 2.0,
        glow_r * 0.85,
        16.0,
        Rgba::hex_alpha(0x8B5CF6, 0.07 * intensity),
    );

    // 4 layered anti-aliased strokes: wide aura -> soft halo -> neon body -> white-hot core
    for (width, alpha_mul, y_off, core_mix) in [
        (16.0f32, 0.11f32, 1.5f32, 0.0f32),
        (8.0f32, 0.24f32, 0.5f32, 0.15f32),
        (3.4f32, 0.78f32, 0.0f32, 0.35f32),
        (1.5f32, 0.98f32, 0.0f32, 0.82f32),
    ] {
        for seg in pts.windows(2) {
            let (x1, y1, u1) = seg[0];
            let (x2, y2, u2) = seg[1];
            let um = (u1 + u2) * 0.5;
            let edge = (um * std::f32::consts::PI).sin().clamp(0.0, 1.0).powf(1.25);
            let center_boost = (-(um - 0.5) * (um - 0.5) / 0.035).exp();
            let base = wave_color(um, shift);
            let c = if core_mix > 0.0 {
                lerp_rgba(
                    base,
                    Rgba::hex_alpha(0xFFFFFF, base.a as f32 / 255.0),
                    core_mix * center_boost,
                )
            } else {
                base
            };
            let a = ((c.a as f32 / 255.0) * edge * alpha_mul * intensity).clamp(0.0, 1.0);
            if a < 0.008 {
                continue;
            }
            p.draw_line(x1, y1 + y_off, x2, y2 + y_off, c.with_alpha(a), width, true);
        }
    }
}

pub fn confirm_pill_size(engine: &D2DEngine, summary: &str, remaining: f64) -> (f32, f32) {
    let secs = remaining.ceil().max(0.0) as u32;
    let sum_spec = FontSpec::ui(font::LABEL, FontWeight::Semibold);
    let (sw, _) = engine.measure_text(summary, sum_spec, 260.0, false);
    let sec_txt = format!("in {secs} s");
    let (tw, _) = engine.measure_text(&sec_txt, FontSpec::ui(font::CALLOUT, FontWeight::Regular), 80.0, false);
    let w = (6.0 + 22.0 + 8.0 + sw.min(260.0) + 8.0 + tw + 8.0 + 1.0 + 8.0 + 58.0 + 6.0 + 44.0 + 8.0).max(220.0);
    (w.ceil(), 36.0)
}

pub fn paint_confirm_pill(
    p: &Painter<'_>,
    pal: &Palette,
    confirm: &super::draw::ConfirmState,
    time: f64,
    w: f32,
    h: f32,
    hits: &mut HitMap,
) {
    hits.clear();
    let rem = confirm.remaining(time);
    let secs = rem.ceil().max(0.0) as u32;
    let hovering = confirm.hover_start.is_some();
    let pr = FRect::new(1.0, 1.0, w - 2.0, h - 2.0);
    let rad = pr.h * 0.5;
    p.fill_rounded_rect(pr, rad, pal.surface);
    p.stroke_rounded_rect(
        pr,
        rad,
        if hovering { pal.accent } else { pal.hairline_strong },
        if hovering { 1.5 } else { 1.0 },
    );

    // Countdown ring
    let rcx = pr.x + 17.0;
    let rcy = pr.y + pr.h * 0.5;
    p.stroke_circle(
        rcx,
        rcy,
        9.5,
        if hovering {
            pal.accent.with_alpha(0.25)
        } else {
            pal.ink.with_alpha(0.12)
        },
        2.2,
    );
    let frac = if confirm.total > 0.0 {
        (rem / confirm.total).clamp(0.0, 1.0) as f32
    } else {
        0.0
    };
    p.draw_arc(rcx, rcy, 9.5, -90.0, 360.0 * frac, pal.accent, 2.2);
    p.draw_text(
        &secs.to_string(),
        FRect::new(rcx - 10.0, rcy - 10.0, 20.0, 20.0),
        FontSpec::mono(10.5, FontWeight::Bold),
        pal.ink,
        TextAlign::Center,
        true,
        false,
    );

    let sum_spec = FontSpec::ui(font::LABEL, FontWeight::Semibold);
    let (sw, _) = p.engine.measure_text(&confirm.summary, sum_spec, 260.0, false);
    let sum_w = sw.min(260.0);
    p.draw_text(
        &confirm.summary,
        FRect::new(pr.x + 34.0, pr.y, sum_w + 2.0, pr.h),
        sum_spec,
        pal.ink,
        TextAlign::Leading,
        true,
        false,
    );

    let sec_txt = format!("in {secs} s");
    let (tw, _) = p
        .engine
        .measure_text(&sec_txt, FontSpec::ui(font::CALLOUT, FontWeight::Regular), 80.0, false);
    let sec_x = pr.x + 34.0 + sum_w + 8.0;
    p.draw_text(
        &sec_txt,
        FRect::new(sec_x, pr.y, tw + 2.0, pr.h),
        FontSpec::ui(font::CALLOUT, FontWeight::Regular),
        pal.ink_muted,
        TextAlign::Leading,
        true,
        false,
    );

    let div_x = sec_x + tw + 8.0;
    p.draw_line(
        div_x,
        pr.y + 8.0,
        div_x,
        pr.y + pr.h - 8.0,
        pal.hairline_strong,
        1.0,
        false,
    );

    let cancel_r = FRect::new(div_x + 8.0, pr.y + 6.0, 56.0, 22.0);
    p.fill_rounded_rect(cancel_r, 11.0, pal.ink.with_alpha(0.08));
    p.draw_text(
        "Cancel",
        cancel_r,
        FontSpec::ui(font::LABEL, FontWeight::Semibold),
        pal.ink,
        TextAlign::Center,
        true,
        false,
    );
    hits.push("confirm_cancel", "", cancel_r);

    let now_r = FRect::new(cancel_r.x + cancel_r.w + 6.0, pr.y + 6.0, 44.0, 22.0);
    p.fill_rounded_rect(now_r, 11.0, pal.accent_soft);
    p.draw_text(
        "Now",
        now_r,
        FontSpec::ui(font::LABEL, FontWeight::Semibold),
        pal.accent,
        TextAlign::Center,
        true,
        false,
    );
    hits.push("confirm_now", "", now_r);
}

// ============================================================================
// Live Multi-Monitor Win32 Layered Overlay Host
// ============================================================================

struct MonitorOverlay {
    rect: MonitorRect,
    draw_hwnd: HWND,
    buddy_hwnd: HWND,
    draw_surface: Option<RenderSurface>,
    buddy_surface: Option<RenderSurface>,
    draw_transparent: bool,
    buddy_transparent: bool,
    draw_visible_capture: bool,
    buddy_visible_capture: bool,
    draw_shown: bool,
    buddy_shown: bool,
    last_buddy_key: u64,
    last_draw_key: u64,
}

pub struct OverlayHost {
    shared: Arc<Mutex<OverlayShared>>,
    engine: Rc<D2DEngine>,
    monitors: Vec<MonitorOverlay>,
    confirm_hwnd: HWND,
    confirm_surface: Option<RenderSurface>,
    confirm_visible: bool,
    voice_bar_hwnd: HWND,
    voice_bar_surface: Option<RenderSurface>,
    voice_bar_visible: bool,
    last_voice_bar_key: u64,
    win_hook: Option<HWINEVENTHOOK>,
    timer_running: bool,
    last_track_check: f64,
}

static OVERLAY_HOST_PTR: AtomicIsize = AtomicIsize::new(0);

impl OverlayHost {
    pub fn new(shared: Arc<Mutex<OverlayShared>>, engine: Rc<D2DEngine>) -> Result<Box<Self>, String> {
        register_overlay_classes()?;
        let mut host = Box::new(OverlayHost {
            shared: shared.clone(),
            engine,
            monitors: Vec::new(),
            confirm_hwnd: HWND::default(),
            confirm_surface: None,
            confirm_visible: false,
            voice_bar_hwnd: HWND::default(),
            voice_bar_surface: None,
            voice_bar_visible: false,
            last_voice_bar_key: 0,
            win_hook: None,
            timer_running: false,
            last_track_check: 0.0,
        });
        let raw_ptr = (&mut *host as *mut OverlayHost) as isize;
        OVERLAY_HOST_PTR.store(raw_ptr, Ordering::SeqCst);
        host.rebuild_monitors()?;
        host.create_confirm_window(raw_ptr)?;
        host.create_voice_bar_window(raw_ptr)?;
        if let Some(m) = host.monitors.first()
            && let Ok(g) = shared.lock()
        {
            g.wake_hwnd.store(m.buddy_hwnd.0 as isize, Ordering::Relaxed);
        }
        Ok(host)
    }

    fn sync_win_event_hook(&mut self, needed: bool) {
        if needed && self.win_hook.is_none() {
            unsafe extern "system" fn hook_proc(
                _hook: HWINEVENTHOOK,
                _event: u32,
                _hwnd: HWND,
                id_object: i32,
                id_child: i32,
                _id_event_thread: u32,
                _dwms_event_time: u32,
            ) {
                if id_object != 0 || id_child != 0 {
                    return;
                }
                let ptr = OVERLAY_HOST_PTR.load(Ordering::Relaxed);
                if ptr != 0 {
                    let host = unsafe { &*(ptr as *const OverlayHost) };
                    if let Some(m) = host.monitors.first() {
                        unsafe {
                            let _ = PostMessageW(Some(m.buddy_hwnd), WM_APP_WIN_TRACK, WPARAM(0), LPARAM(0));
                        }
                    }
                }
            }
            unsafe {
                let h = SetWinEventHook(
                    EVENT_OBJECT_DESTROY,
                    EVENT_OBJECT_LOCATIONCHANGE,
                    None,
                    Some(hook_proc),
                    0,
                    0,
                    WINEVENT_OUTOFCONTEXT,
                );
                if !h.is_invalid() {
                    self.win_hook = Some(h);
                }
            }
        } else if !needed && let Some(h) = self.win_hook.take() {
            unsafe {
                let _ = UnhookWinEvent(h);
            }
        }
        let _ = EVENT_OBJECT_HIDE;
    }

    fn rebuild_monitors(&mut self) -> Result<(), String> {
        for m in self.monitors.drain(..) {
            unsafe {
                let _ = DestroyWindow(m.draw_hwnd);
                let _ = DestroyWindow(m.buddy_hwnd);
            }
        }
        let raw_ptr = OVERLAY_HOST_PTR.load(Ordering::Relaxed);
        let hinst = unsafe { GetModuleHandleW(None).unwrap_or_default() };
        let ex_style = WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW;

        for rect in enumerate_monitors() {
            let draw_hwnd = unsafe {
                CreateWindowExW(
                    ex_style,
                    w!("VoxisDrawOverlay"),
                    w!("Voxis Draw"),
                    WS_POPUP,
                    rect.x,
                    rect.y,
                    rect.w,
                    rect.h,
                    None,
                    None,
                    Some(hinst.into()),
                    Some(raw_ptr as *const std::ffi::c_void),
                )
            }
            .map_err(|e| format!("create draw window: {e}"))?;

            let buddy_hwnd = unsafe {
                CreateWindowExW(
                    ex_style,
                    w!("VoxisBuddyOverlay"),
                    w!("Voxis Buddy"),
                    WS_POPUP,
                    rect.x,
                    rect.y,
                    rect.w,
                    rect.h,
                    None,
                    None,
                    Some(hinst.into()),
                    Some(raw_ptr as *const std::ffi::c_void),
                )
            }
            .map_err(|e| format!("create buddy window: {e}"))?;

            unsafe {
                let _ = SetWindowDisplayAffinity(draw_hwnd, WDA_EXCLUDEFROMCAPTURE);
                let _ = SetWindowDisplayAffinity(buddy_hwnd, WDA_EXCLUDEFROMCAPTURE);
                let _ = ShowWindow(draw_hwnd, SW_HIDE);
                let _ = ShowWindow(buddy_hwnd, SW_HIDE);
            }
            self.monitors.push(MonitorOverlay {
                rect,
                draw_hwnd,
                buddy_hwnd,
                draw_surface: None,
                buddy_surface: None,
                draw_transparent: true,
                buddy_transparent: true,
                draw_visible_capture: false,
                buddy_visible_capture: false,
                draw_shown: false,
                buddy_shown: false,
                last_buddy_key: 0,
                last_draw_key: 0,
            });
        }
        Ok(())
    }

    fn create_confirm_window(&mut self, raw_ptr: isize) -> Result<(), String> {
        let hinst = unsafe { GetModuleHandleW(None).unwrap_or_default() };
        let ex_style = WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW;
        let hwnd = unsafe {
            CreateWindowExW(
                ex_style,
                w!("VoxisConfirmPill"),
                w!("Voxis Confirm"),
                WS_POPUP,
                0,
                0,
                320,
                40,
                None,
                None,
                Some(hinst.into()),
                Some(raw_ptr as *const std::ffi::c_void),
            )
        }
        .map_err(|e| format!("create confirm pill: {e}"))?;
        unsafe {
            let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
        self.confirm_hwnd = hwnd;
        Ok(())
    }

    fn create_voice_bar_window(&mut self, raw_ptr: isize) -> Result<(), String> {
        let hinst = unsafe { GetModuleHandleW(None).unwrap_or_default() };
        let ex_style = WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW;
        let hwnd = unsafe {
            CreateWindowExW(
                ex_style,
                w!("VoxisVoiceBar"),
                w!("Voxis Listening"),
                WS_POPUP,
                0,
                0,
                (VOICE_BAR_W + VOICE_BAR_PAD * 2.0) as i32,
                (VOICE_BAR_H + VOICE_BAR_PAD * 2.0) as i32,
                None,
                None,
                Some(hinst.into()),
                Some(raw_ptr as *const std::ffi::c_void),
            )
        }
        .map_err(|e| format!("create voice bar: {e}"))?;
        unsafe {
            let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
        self.voice_bar_hwnd = hwnd;
        Ok(())
    }

    pub fn step(&mut self) {
        let pointer = cursor_pos_px();
        let pal = Palette::detect();

        let (needs_timer, has_tracked_windows, should_track, now) = {
            let Ok(mut g) = self.shared.lock() else {
                return;
            };
            let now = g.now();
            g.buddy.advance(pointer, now);
            g.board.tick(now);
            let voice_active = g.voice_live || g.voice_listening || g.voice_speaking;
            let active = g.buddy.needs_active_timer(&g.board) || (voice_active && !g.buddy.reduce_motion);
            let has_tracked = g.board.items.iter().any(|i| i.window.is_some());
            let track = now - self.last_track_check >= 0.125 && has_tracked;
            (active, has_tracked, track, now)
        };

        self.sync_win_event_hook(has_tracked_windows);
        if should_track {
            self.last_track_check = now;
            self.track_windows(now);
        }

        self.sync_timer(needs_timer);
        self.paint_all(&pal, pointer, needs_timer);
    }

    fn sync_timer(&mut self, active: bool) {
        let Some(m) = self.monitors.first() else {
            return;
        };
        if active && !self.timer_running {
            unsafe {
                let _ = SetTimer(Some(m.buddy_hwnd), TIMER_TICK_ID, 16, None);
            }
            self.timer_running = true;
        } else if !active && self.timer_running {
            unsafe {
                let _ = KillTimer(Some(m.buddy_hwnd), TIMER_TICK_ID);
            }
            self.timer_running = false;
        }
    }

    fn track_windows(&mut self, now: f64) {
        let Ok(mut g) = self.shared.lock() else {
            return;
        };
        let hwnds: Vec<isize> = g
            .board
            .items
            .iter()
            .filter(|i| !i.on_element)
            .filter_map(|i| i.window)
            .collect();
        for hw in hwnds {
            let Some((nx, ny)) = window_origin(hw) else {
                g.board.dismiss_window(hw, false);
                g.window_origins.remove(&hw);
                continue;
            };
            if let Some(&(ox, oy)) = g.window_origins.get(&hw) {
                let dx = (nx - ox) as f64;
                let dy = (ny - oy) as f64;
                if dx.abs() > 0.5 || dy.abs() > 0.5 {
                    g.window_origins.insert(hw, (nx, ny));
                    g.board.move_window(hw, dx, dy, now);
                }
            } else {
                g.window_origins.insert(hw, (nx, ny));
            }
        }
    }

    fn paint_all(&mut self, pal: &Palette, pointer_px: Point2, animating: bool) {
        use std::hash::{Hash, Hasher};

        let Ok(mut g) = self.shared.lock() else {
            return;
        };
        let now = g.buddy.pose.time;
        let allow_draw_capture = g.drawings_visible && g.drawing_enabled && !g.private_mode;
        let allow_buddy_capture = g.let_model_see_voxis;
        let draw_active = g.drawing_enabled && !g.board.items.is_empty();
        let buddy_active = g.buddy.state != BuddyState::Idle
            || !g.buddy.label_text.is_empty()
            || g.buddy.bubble.is_some()
            || g.buddy.confirm.is_some()
            || g.buddy.flight.is_some()
            || g.buddy.ripple.is_some();
        if !g.buddy.follow_pointer
            && g.buddy.state == BuddyState::Listening
            && g.buddy.flight.is_none()
            && g.buddy.ripple.is_none()
            && g.buddy.burst_start.is_none()
            && let Some(m) = self.monitors.first()
        {
            g.buddy.pose.tip = Point2::new(
                (m.rect.x + m.rect.w) as f64 - 140.0,
                (m.rect.y + m.rect.h) as f64 - 68.0,
            );
        }
        let buddy_should_show = g.buddy.visible && (buddy_active || g.buddy.follow_pointer);

        let draw_key = if draw_active {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            g.board.items.len().hash(&mut h);
            for item in &g.board.items {
                item.id.hash(&mut h);
                item.place.rect.x.to_bits().hash(&mut h);
                item.place.rect.y.to_bits().hash(&mut h);
                item.place.rect.w.to_bits().hash(&mut h);
                item.place.rect.h.to_bits().hash(&mut h);
                item.opacity(now).to_bits().hash(&mut h);
                item.progress(now, g.buddy.reduce_motion).to_bits().hash(&mut h);
            }
            if animating && g.board.has_active_animation(now) {
                ((now * 60.0) as u64).hash(&mut h);
            }
            h.finish() | 1
        } else {
            0
        };

        let buddy_key = if buddy_should_show {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            g.buddy.visible.hash(&mut h);
            std::mem::discriminant(&g.buddy.state).hash(&mut h);
            g.buddy.label_text.hash(&mut h);
            g.buddy.pose.tip.x.to_bits().hash(&mut h);
            g.buddy.pose.tip.y.to_bits().hash(&mut h);
            g.buddy
                .bubble
                .as_ref()
                .map(|b| (&b.text, b.style == BubbleStyle::Transcript))
                .hash(&mut h);
            g.buddy.flight.is_some().hash(&mut h);
            g.buddy.ripple.is_some().hash(&mut h);
            g.buddy.burst_start.is_some().hash(&mut h);
            g.buddy.confirm.as_ref().map(|c| &c.id).hash(&mut h);
            if animating {
                ((now * 60.0) as u64).hash(&mut h);
            }
            h.finish() | 1
        } else {
            0
        };

        for m in &mut self.monitors {
            if m.draw_visible_capture != allow_draw_capture {
                m.draw_visible_capture = allow_draw_capture;
                unsafe {
                    let _ = SetWindowDisplayAffinity(
                        m.draw_hwnd,
                        if allow_draw_capture {
                            WDA_NONE
                        } else {
                            WDA_EXCLUDEFROMCAPTURE
                        },
                    );
                }
            }
            if m.buddy_visible_capture != allow_buddy_capture {
                m.buddy_visible_capture = allow_buddy_capture;
                unsafe {
                    let _ = SetWindowDisplayAffinity(
                        m.buddy_hwnd,
                        if allow_buddy_capture {
                            WDA_NONE
                        } else {
                            WDA_EXCLUDEFROMCAPTURE
                        },
                    );
                }
            }

            let w = m.rect.w as u32;
            let h = m.rect.h as u32;

            if !draw_active {
                if m.draw_shown {
                    unsafe {
                        let _ = ShowWindow(m.draw_hwnd, SW_HIDE);
                    }
                    m.draw_shown = false;
                }
                m.last_draw_key = 0;
                g.draw_hits.clear();
                set_click_through(m.draw_hwnd, true, &mut m.draw_transparent);
            } else {
                if !m.draw_shown {
                    unsafe {
                        let _ = ShowWindow(m.draw_hwnd, SW_SHOWNOACTIVATE);
                    }
                    m.draw_shown = true;
                }
                if m.last_draw_key != draw_key {
                    m.last_draw_key = draw_key;
                    if m.draw_surface
                        .as_ref()
                        .is_none_or(|s| s.width_px != w || s.height_px != h)
                    {
                        m.draw_surface = self.engine.create_surface(w, h, m.rect.scale).ok();
                    }
                    if let Some(ds) = m.draw_surface.as_mut() {
                        ds.begin_draw();
                        {
                            let p = Painter::new(&self.engine, ds);
                            p.clear(Rgba { r: 0, g: 0, b: 0, a: 0 });
                            let rm = g.buddy.reduce_motion;
                            let mut local_hits = HitMap::default();
                            paint_draw_board(
                                &p,
                                pal,
                                &g.board,
                                &mut local_hits,
                                m.rect.bounds_px(),
                                m.rect.scale,
                                now,
                                pointer_px,
                                rm,
                            );
                            g.draw_hits = local_hits;
                        }
                        let _ = ds.end_draw();
                        let _ = ds.update_layered(m.draw_hwnd, m.rect.x, m.rect.y, 255);
                    }
                }
                // Toggle draw click-through only when pointer hovers an interactive drawing/card
                let local_dip_x = (pointer_px.x as f32 - m.rect.x as f32) / m.rect.scale;
                let local_dip_y = (pointer_px.y as f32 - m.rect.y as f32) / m.rect.scale;
                let over_draw = g.draw_hits.hit_test(local_dip_x, local_dip_y).is_some();
                set_click_through(m.draw_hwnd, !over_draw, &mut m.draw_transparent);
            }

            if !buddy_should_show {
                if m.buddy_shown {
                    unsafe {
                        let _ = ShowWindow(m.buddy_hwnd, SW_HIDE);
                    }
                    m.buddy_shown = false;
                }
                m.last_buddy_key = 0;
                g.label_pill_rect_px = None;
                g.bubble_rect_px = None;
                set_click_through(m.buddy_hwnd, true, &mut m.buddy_transparent);
            } else {
                if !m.buddy_shown {
                    unsafe {
                        let _ = ShowWindow(m.buddy_hwnd, SW_SHOWNOACTIVATE);
                    }
                    m.buddy_shown = true;
                }
                if m.last_buddy_key != buddy_key {
                    m.last_buddy_key = buddy_key;
                    if m.buddy_surface
                        .as_ref()
                        .is_none_or(|s| s.width_px != w || s.height_px != h)
                    {
                        m.buddy_surface = self.engine.create_surface(w, h, m.rect.scale).ok();
                    }
                    if let Some(bs) = m.buddy_surface.as_mut() {
                        bs.begin_draw();
                        {
                            let p = Painter::new(&self.engine, bs);
                            p.clear(Rgba { r: 0, g: 0, b: 0, a: 0 });
                            paint_buddy_surface(&p, pal, &mut g, m.rect.bounds_px(), m.rect.scale);
                        }
                        let _ = bs.end_draw();
                        let _ = bs.update_layered(m.buddy_hwnd, m.rect.x, m.rect.y, 255);
                    }
                }
                let over_pill_or_bubble = g
                    .label_pill_rect_px
                    .is_some_and(|r| r.contains(pointer_px.x as f32, pointer_px.y as f32))
                    || g.bubble_rect_px
                        .is_some_and(|r| r.contains(pointer_px.x as f32, pointer_px.y as f32));
                set_click_through(m.buddy_hwnd, !over_pill_or_bubble, &mut m.buddy_transparent);
            }
        }

        // Separate ConfirmPill topmost interactive window
        if let Some(confirm) = g.buddy.confirm.clone() {
            let active_mon = self
                .monitors
                .iter()
                .find(|m| m.rect.bounds_px().contains(g.buddy.pose.tip))
                .or_else(|| self.monitors.first())
                .map(|m| m.rect.clone());
            if let Some(mon) = active_mon {
                let rem = confirm.remaining(now);
                let (cw_dip, ch_dip) = confirm_pill_size(&self.engine, &confirm.summary, rem);
                let cw_px = (cw_dip * mon.scale).ceil() as i32;
                let ch_px = (ch_dip * mon.scale).ceil() as i32;
                let center_px_x = (g.buddy.pose.tip.x + buddy::TIP_TO_CENTER_X * mon.scale as f64) as i32;
                let center_px_y = (g.buddy.pose.tip.y + buddy::TIP_TO_CENTER_Y * mon.scale as f64) as i32;
                let px = (center_px_x - cw_px / 2).clamp(mon.x + 8, (mon.x + mon.w - cw_px - 8).max(mon.x + 8));
                let py = (center_px_y + (buddy::PILL_GAP as f32 * mon.scale) as i32)
                    .clamp(mon.y + 8, (mon.y + mon.h - ch_px - 8).max(mon.y + 8));

                if self
                    .confirm_surface
                    .as_ref()
                    .is_none_or(|s| s.width_px != cw_px as u32 || s.height_px != ch_px as u32)
                {
                    self.confirm_surface = self.engine.create_surface(cw_px as u32, ch_px as u32, mon.scale).ok();
                }
                if let Some(cs) = self.confirm_surface.as_mut() {
                    cs.begin_draw();
                    {
                        let p = Painter::new(&self.engine, cs);
                        p.clear(Rgba { r: 0, g: 0, b: 0, a: 0 });
                        paint_confirm_pill(&p, pal, &confirm, now, cw_dip, ch_dip, &mut g.confirm_hits);
                    }
                    let _ = cs.end_draw();
                    let _ = cs.update_layered(self.confirm_hwnd, px, py, 255);
                }
                unsafe {
                    let _ = SetWindowPos(
                        self.confirm_hwnd,
                        Some(HWND(-1isize as *mut std::ffi::c_void)),
                        px,
                        py,
                        cw_px,
                        ch_px,
                        windows::Win32::UI::WindowsAndMessaging::SWP_NOACTIVATE
                            | windows::Win32::UI::WindowsAndMessaging::SWP_SHOWWINDOW,
                    );
                }
                self.confirm_visible = true;
                g.confirm_pill_rect_px = Some(FRect::new(px as f32, py as f32, cw_px as f32, ch_px as f32));
            }
        } else if self.confirm_visible {
            unsafe {
                let _ = ShowWindow(self.confirm_hwnd, SW_HIDE);
            }
            self.confirm_visible = false;
            g.confirm_pill_rect_px = None;
        }

        // Bottom-center Gemini-style listening / speaking waveform pill (zero text, click-through).
        let voice_active = g.voice_live || g.voice_listening || g.voice_speaking;
        if voice_active && !self.voice_bar_hwnd.0.is_null() {
            let active_mon = self
                .monitors
                .iter()
                .find(|m| m.rect.bounds_px().contains(pointer_px))
                .or_else(|| self.monitors.first())
                .map(|m| m.rect.clone());
            if let Some(mon) = active_mon {
                let sw_dip = VOICE_BAR_W + VOICE_BAR_PAD * 2.0;
                let sh_dip = VOICE_BAR_H + VOICE_BAR_PAD * 2.0;
                let sw_px = (sw_dip * mon.scale).ceil() as i32;
                let sh_px = (sh_dip * mon.scale).ceil() as i32;
                let px = mon.x + (mon.w - sw_px) / 2;
                let py = (mon.y + mon.h - sh_px - (44.0 * mon.scale) as i32).max(mon.y + 8);
                let mut vh = std::collections::hash_map::DefaultHasher::new();
                g.voice_listening.hash(&mut vh);
                g.voice_speaking.hash(&mut vh);
                ((g.voice_level * 32.0) as i32).hash(&mut vh);
                g.buddy.reduce_motion.hash(&mut vh);
                if !g.buddy.reduce_motion {
                    ((now * 60.0) as u64).hash(&mut vh);
                }
                let vkey = vh.finish() | 1;
                if self.last_voice_bar_key != vkey || !self.voice_bar_visible {
                    self.last_voice_bar_key = vkey;
                    if self
                        .voice_bar_surface
                        .as_ref()
                        .is_none_or(|s| s.width_px != sw_px as u32 || s.height_px != sh_px as u32)
                    {
                        self.voice_bar_surface = self.engine.create_surface(sw_px as u32, sh_px as u32, mon.scale).ok();
                    }
                    if let Some(vs) = self.voice_bar_surface.as_mut() {
                        vs.begin_draw();
                        {
                            let p = Painter::new(&self.engine, vs);
                            p.clear(Rgba { r: 0, g: 0, b: 0, a: 0 });
                            paint_voice_bar(
                                &p,
                                sw_dip,
                                sh_dip,
                                now,
                                g.voice_listening,
                                g.voice_speaking,
                                g.voice_level,
                                g.buddy.reduce_motion,
                            );
                        }
                        let _ = vs.end_draw();
                        let _ = vs.update_layered(self.voice_bar_hwnd, px, py, 255);
                    }
                    unsafe {
                        let _ = SetWindowPos(
                            self.voice_bar_hwnd,
                            Some(HWND(-1isize as *mut std::ffi::c_void)),
                            px,
                            py,
                            sw_px,
                            sh_px,
                            windows::Win32::UI::WindowsAndMessaging::SWP_NOACTIVATE
                                | windows::Win32::UI::WindowsAndMessaging::SWP_SHOWWINDOW,
                        );
                    }
                }
                self.voice_bar_visible = true;
                g.voice_bar_rect_px = Some(FRect::new(px as f32, py as f32, sw_px as f32, sh_px as f32));
            }
        } else if self.voice_bar_visible {
            unsafe {
                let _ = ShowWindow(self.voice_bar_hwnd, SW_HIDE);
            }
            self.voice_bar_visible = false;
            self.last_voice_bar_key = 0;
            g.voice_bar_rect_px = None;
        }
    }
}

impl Drop for OverlayHost {
    fn drop(&mut self) {
        self.sync_timer(false);
        if let Some(h) = self.win_hook.take() {
            unsafe {
                let _ = UnhookWinEvent(h);
            }
        }
        for m in self.monitors.drain(..) {
            unsafe {
                let _ = DestroyWindow(m.draw_hwnd);
                let _ = DestroyWindow(m.buddy_hwnd);
            }
        }
        if !self.confirm_hwnd.0.is_null() {
            unsafe {
                let _ = DestroyWindow(self.confirm_hwnd);
            }
        }
        if !self.voice_bar_hwnd.0.is_null() {
            unsafe {
                let _ = DestroyWindow(self.voice_bar_hwnd);
            }
        }
        OVERLAY_HOST_PTR.store(0, Ordering::SeqCst);
    }
}

fn set_click_through(hwnd: HWND, transparent: bool, cached: &mut bool) {
    if *cached == transparent {
        return;
    }
    *cached = transparent;
    unsafe {
        let mut ex = GetWindowLongPtrW(hwnd, windows::Win32::UI::WindowsAndMessaging::GWL_EXSTYLE) as u32;
        if transparent {
            ex |= WS_EX_TRANSPARENT.0;
        } else {
            ex &= !WS_EX_TRANSPARENT.0;
        }
        SetWindowLongPtrW(hwnd, windows::Win32::UI::WindowsAndMessaging::GWL_EXSTYLE, ex as isize);
    }
}

fn register_overlay_classes() -> Result<(), String> {
    let hinst = unsafe { GetModuleHandleW(None).unwrap_or_default() };
    for (name, proc) in [
        (
            w!("VoxisDrawOverlay"),
            draw_wnd_proc as unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
        ),
        (
            w!("VoxisBuddyOverlay"),
            buddy_wnd_proc as unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
        ),
        (
            w!("VoxisConfirmPill"),
            confirm_wnd_proc as unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
        ),
        (
            w!("VoxisVoiceBar"),
            voice_bar_wnd_proc as unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
        ),
    ] {
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(proc),
            hInstance: hinst.into(),
            lpszClassName: name,
            ..Default::default()
        };
        unsafe {
            RegisterClassW(&wc);
        }
    }
    Ok(())
}

unsafe extern "system" fn voice_bar_wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

unsafe extern "system" fn draw_wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_LBUTTONDOWN {
        let extra = unsafe { GetMessageExtraInfo().0 } as usize;
        if extra as i64 == voxis_client_core::safety::EVENT_TAG {
            return LRESULT(0);
        }
        let ptr = OVERLAY_HOST_PTR.load(Ordering::Relaxed);
        if ptr != 0 {
            let host = unsafe { &mut *(ptr as *mut OverlayHost) };
            let x_px = (lparam.0 & 0xFFFF) as i16 as f32;
            let y_px = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
            let scale = host
                .monitors
                .iter()
                .find(|m| m.draw_hwnd == hwnd)
                .map(|m| m.rect.scale)
                .unwrap_or(1.0);
            if let Ok(mut g) = host.shared.lock() {
                if let Some((hit_id, arg)) = g.draw_hits.hit_test(x_px / scale, y_px / scale) {
                    let arg_owned = arg.to_string();
                    match hit_id {
                        "draw_copy" => {
                            if let Some(txt) = g
                                .board
                                .items
                                .iter()
                                .find(|i| i.id == arg_owned)
                                .and_then(|i| i.spec.text.clone())
                            {
                                clipboard_set_text(&txt);
                            }
                        }
                        "draw_close" | "draw_card" => {
                            g.board.dismiss(&arg_owned, true);
                            g.wake_overlay();
                        }
                        _ => {}
                    }
                }
            }
        }
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

unsafe extern "system" fn buddy_wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let ptr = OVERLAY_HOST_PTR.load(Ordering::Relaxed);
    match msg {
        WM_APP_OVERLAY_WAKE | WM_TIMER => {
            if ptr != 0 {
                let host = unsafe { &mut *(ptr as *mut OverlayHost) };
                host.step();
            }
            LRESULT(0)
        }
        WM_APP_WIN_TRACK => {
            if ptr != 0 {
                let host = unsafe { &mut *(ptr as *mut OverlayHost) };
                let now = host.shared.lock().map(|g| g.now()).unwrap_or(0.0);
                host.track_windows(now);
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let extra = unsafe { GetMessageExtraInfo().0 } as usize;
            if extra as i64 == voxis_client_core::safety::EVENT_TAG {
                return LRESULT(0);
            }
            if ptr != 0 {
                let host = unsafe { &mut *(ptr as *mut OverlayHost) };
                let x_px = (lparam.0 & 0xFFFF) as i16 as f32;
                let y_px = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
                let scale = host
                    .monitors
                    .iter()
                    .find(|m| m.buddy_hwnd == hwnd)
                    .map(|m| m.rect.scale)
                    .unwrap_or(1.0);
                if let Ok(mut g) = host.shared.lock() {
                    if let Some((hit, _arg)) = g.pill_hits.hit_test(x_px / scale, y_px / scale)
                        && hit == "pill_stop"
                    {
                        g.buddy.stop_requested = true;
                        g.ui_events.push(OverlayUiEvent::StopRequested);
                    } else if let Some((hit, arg)) = g.bubble_hits.hit_test(x_px / scale, y_px / scale)
                        && hit == "bubble_copy"
                    {
                        clipboard_set_text(arg);
                    }
                }
            }
            LRESULT(0)
        }
        WM_DESTROY => LRESULT(0),
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

unsafe extern "system" fn confirm_wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let extra = unsafe { GetMessageExtraInfo().0 } as usize;
    let ptr = OVERLAY_HOST_PTR.load(Ordering::Relaxed);
    match msg {
        WM_MOUSEMOVE => {
            let mut tme = TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: hwnd,
                dwHoverTime: 0,
            };
            unsafe {
                let _ = TrackMouseEvent(&mut tme);
            }
            if ptr != 0 {
                let host = unsafe { &mut *(ptr as *mut OverlayHost) };
                if let Ok(mut g) = host.shared.lock() {
                    let now = g.now();
                    g.buddy.hover_confirm(true, now);
                }
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            if ptr != 0 {
                let host = unsafe { &mut *(ptr as *mut OverlayHost) };
                if let Ok(mut g) = host.shared.lock() {
                    let now = g.now();
                    g.buddy.hover_confirm(false, now);
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONUP | WM_LBUTTONDOWN => {
            if extra as i64 == voxis_client_core::safety::EVENT_TAG {
                return LRESULT(0);
            }
            if msg == WM_LBUTTONUP && ptr != 0 {
                let host = unsafe { &mut *(ptr as *mut OverlayHost) };
                let x_px = (lparam.0 & 0xFFFF) as i16 as f32;
                let y_px = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
                let scale = host.confirm_surface.as_ref().map(|s| s.scale).unwrap_or(1.0);
                if let Ok(mut g) = host.shared.lock() {
                    let now = g.now();
                    if let Some((hit, _)) = g.confirm_hits.hit_test(x_px / scale, y_px / scale) {
                        match hit {
                            "confirm_now" => {
                                g.buddy.answer_confirm(true, ConfirmSource::Click, extra, now);
                                g.wake_overlay();
                            }
                            "confirm_cancel" => {
                                g.buddy.answer_confirm(false, ConfirmSource::Click, extra, now);
                                g.wake_overlay();
                            }
                            _ => {}
                        }
                    }
                }
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            if extra as i64 == voxis_client_core::safety::EVENT_TAG {
                return LRESULT(0);
            }
            // Esc cancels; Return/Space MUST NEVER approve.
            if wparam.0 == 0x1B && ptr != 0 {
                let host = unsafe { &mut *(ptr as *mut OverlayHost) };
                if let Ok(mut g) = host.shared.lock() {
                    let now = g.now();
                    g.buddy.answer_confirm(false, ConfirmSource::Key, extra, now);
                    g.wake_overlay();
                }
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use voxis_client_core::protocol::Target;

    #[test]
    fn task_active_switches_buddy_to_working_and_done_bursts() {
        let shared = Arc::new(Mutex::new(OverlayShared::new()));
        {
            let mut g = shared.lock().unwrap();
            g.buddy.follow_pointer = false;
            g.buddy.set_state(BuddyState::Listening, Some("Listening".into()), 0.1);
        }
        let mut backend = WinOverlayBackend::new(shared.clone());
        backend.on_task_updated(&TaskUpdated {
            state: "active".into(),
            title: "Click button".into(),
            ..Default::default()
        });
        {
            let g = shared.lock().unwrap();
            assert_eq!(g.buddy.state, BuddyState::Working);
            assert!(!g.buddy.needs_active_timer(&g.board));
        }

        backend.on_task_updated(&TaskUpdated {
            state: "done".into(),
            title: "Click button".into(),
            ..Default::default()
        });
        {
            let g = shared.lock().unwrap();
            assert_eq!(g.buddy.state, BuddyState::Done);
            assert!(g.buddy.burst_start.is_some());
            assert!(g.buddy.state_reset.is_some());
            assert!(g.buddy.needs_active_timer(&g.board));
        }
    }

    #[test]
    fn safety_started_and_target_action_share_bezier_flight_without_reset() {
        let shared = Arc::new(Mutex::new(OverlayShared::new()));
        {
            let mut g = shared.lock().unwrap();
            g.buddy.follow_pointer = false;
            g.buddy.visible = false;
            g.buddy.pose.tip = Point2::new(100.0, 100.0);
            g.last_mapping = Some(Mapping {
                region: [0.0, 0.0, 1920.0, 1080.0],
                frame: [1920, 1080],
            });
        }
        let mut backend = WinOverlayBackend::new(shared.clone());
        backend.on_safety_started(&SafetyEvent {
            cmd_id: "c1".into(),
            target: Some(Target {
                x: 800.0,
                y: 500.0,
                display: None,
            }),
            ..Default::default()
        });
        let started_at = {
            let g = shared.lock().unwrap();
            assert!(!g.buddy.visible);
            assert_eq!(g.buddy.state, BuddyState::Working);
            let f = g.buddy.flight.as_ref().expect("flight planned");
            assert!((0.22..=0.32).contains(&f.duration));
            f.start_time
        };
        backend.on_target_action(800.5, 500.5);
        {
            let g = shared.lock().unwrap();
            assert!(!g.buddy.visible);
            let f = g.buddy.flight.as_ref().expect("flight still running");
            assert_eq!(f.start_time, started_at);
        }
    }

    #[test]
    fn say_and_live_transcript_emit_events_without_screen_bubble_and_arrow_has_zero_draw_time() {
        let shared = Arc::new(Mutex::new(OverlayShared::new()));
        let mut backend = WinOverlayBackend::new(shared.clone());
        backend.on_say("Hello");
        backend.on_live_transcript(&LiveTranscript {
            text: "Hi".into(),
            is_final: Some(true),
            role: voxis_client_core::protocol::Speaker::User,
        });
        let mut arrow = DrawCommand::new(DrawShape::Arrow);
        arrow.nums = vec![10, 10, 100, 100];
        arrow.keep = true;
        backend.on_draw_line(&arrow, None, None).unwrap();

        let g = shared.lock().unwrap();
        assert!(g.buddy.bubble.is_none());
        assert_eq!(g.ui_events.len(), 2);
        assert_eq!(g.board.items.len(), 1);
        assert_eq!(g.board.items[0].draw_time, 0.0);
    }

    #[test]
    fn open_target_flies_and_labels_buddy() {
        let shared = Arc::new(Mutex::new(OverlayShared::new()));
        {
            let mut g = shared.lock().unwrap();
            g.buddy.follow_pointer = false;
            g.buddy.pose.tip = Point2::new(50.0, 50.0);
            g.last_mapping = Some(Mapping {
                region: [0.0, 0.0, 1200.0, 800.0],
                frame: [1200, 800],
            });
        }
        let mut backend = WinOverlayBackend::new(shared.clone());
        backend.on_open_target("notepad");
        let g = shared.lock().unwrap();
        assert!(g.buddy.visible);
        assert_eq!(g.buddy.state, BuddyState::Working);
        assert_eq!(g.buddy.label_text, "Opening notepad");
        assert!(g.buddy.flight.is_some());
        assert!(g.buddy.ripple.is_some());
    }

    #[test]
    fn voice_bar_heights_respond_to_speaking_listening_and_reduce_motion() {
        let calm = voice_bar_heights(0.5, true, false, 0.0, false);
        let loud = voice_bar_heights(0.5, true, false, 1.0, false);
        let talk = voice_bar_heights(0.5, false, true, 0.2, false);
        let reduced = voice_bar_heights(0.5, true, false, 0.0, true);
        let reduced_later = voice_bar_heights(2.5, true, false, 0.0, true);
        assert_eq!(reduced, reduced_later);
        assert!(loud.iter().sum::<f32>() > calm.iter().sum::<f32>());
        assert!(talk.iter().sum::<f32>() > calm.iter().sum::<f32>());
        assert!(talk.iter().all(|h| (0.0..=1.0).contains(h)));
    }
}
