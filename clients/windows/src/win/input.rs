//! Input. Background mode: window messages posted to the bound target only
//! (the window under the point, or the target's focused window), checked
//! against the target's pid and start time; the pointer never moves.
//! Drive mode: SendInput records tagged with EVENT_TAG in dwExtraInfo,
//! refused while the user holds a modifier (keys the agent holds aside), kept
//! on the target's window in Private mode; what the agent holds is tracked
//! and released (`keys::drive`, `Input::release_all`).

use std::time::Duration;

use voxis_client_core::backend::Input;
use voxis_client_core::plan::{Held, PlannedEvent};
use voxis_client_core::privacy::TargetBinding;
use voxis_client_core::protocol::Mode;
use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetKeyboardLayout, HKL, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBD_EVENT_FLAGS,
    KEYBDINPUT, MAPVK_VK_TO_VSC, MOUSE_EVENT_FLAGS, MOUSEINPUT, MapVirtualKeyW, SendInput, VIRTUAL_KEY, VkKeyScanExW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GUITHREADINFO, GetClassNameW, GetCursorPos, GetForegroundWindow, GetGUIThreadInfo, GetSystemMetrics,
    GetWindowThreadProcessId, PostMessageW, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
    SM_YVIRTUALSCREEN, WindowFromPoint,
};

use super::{monitor, probe};
use crate::background::{self, Msg};
use crate::keys::{self, EXTRA_INFO, Record};
use crate::winlist;

/// Holds what the agent holds down in drive mode, so the modifier guard
/// skips it and `release_all` lets go of it.
#[derive(Default)]
pub struct WinInput {
    held: Held,
    /// The layout the keys in `held` went down with (public #1561).
    held_layout: keys::HeldLayout<HKL>,
    /// Tracks the PID that received the start of a `Ctrl+W` close-tab burst so
    /// closing the last browser tab never spills `Ctrl+W` into the app behind it.
    last_ctrl_w: Option<(u32, std::time::Instant)>,
}

fn err(what: &'static str) -> impl Fn(windows::core::Error) -> String {
    move |e| format!("input: {what}: {e}")
}

/// The window is the bound instance's (same pid, same start time).
fn owned_by(h: HWND, target: TargetBinding) -> bool {
    !h.0.is_null() && probe::pid_of(h) == target.pid && probe::start_time(target.pid) == Some(target.start_time)
}

/// The target's control that takes keys: the thread's focus window; when
/// that is null (the app is in the background, so Windows reports no
/// focus), the caret's window, then the thread's active window, then the
/// topmost window. Each candidate must belong to the target.
fn focus_window(target: TargetBinding) -> Result<HWND, String> {
    let windows = probe::windows();
    let top = winlist::paint_order(&windows, target)
        .last()
        .map(|(h, _)| probe::hwnd(*h))
        .ok_or("off_target_window")?;
    // A Store app's input thread is its CoreWindow's, not the frame host's.
    let top = probe::hwnd(probe::owner_of(top).1);
    // SAFETY: plain queries on a window of the target.
    unsafe {
        let thread = GetWindowThreadProcessId(top, None);
        let mut gui = GUITHREADINFO {
            cbSize: size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        let candidates = if GetGUIThreadInfo(thread, &mut gui).is_ok() {
            [gui.hwndFocus, gui.hwndCaret, gui.hwndActive].map(|h| h.0 as isize)
        } else {
            [0; 3]
        };
        let h = probe::hwnd(winlist::first_window(&candidates, top.0 as isize));
        if !owned_by(h, target) {
            return Err("off_target_window".into());
        }
        Ok(h)
    }
}

fn post(h: HWND, msg: u32, wparam: usize, lparam: isize) -> Result<(), String> {
    // SAFETY: PostMessageW copies the values; the window was checked to be the target's.
    unsafe { PostMessageW(Some(h), msg, WPARAM(wparam), LPARAM(lparam)) }.map_err(err("post"))
}

fn background(events: &[PlannedEvent], target: TargetBinding) -> Result<&'static str, String> {
    let msgs = background::messages(events)?;
    let mut focus: Option<HWND> = None;
    for m in msgs {
        match m {
            Msg::Mouse { msg, x, y, wparam } => {
                let screen = POINT {
                    x: x.floor() as i32,
                    y: y.floor() as i32,
                };
                // SAFETY: plain queries; the result is checked before use.
                let h = unsafe { WindowFromPoint(screen) };
                if !owned_by(h, target) {
                    return Err("off_target_window".into());
                }
                let mut client = screen;
                // SAFETY: valid window and out pointer.
                unsafe {
                    let _ = ScreenToClient(h, &mut client);
                }
                post(h, msg, wparam, background::point_lparam(client.x, client.y))?;
            }
            Msg::Wheel { msg, x, y, delta } => {
                let screen = POINT {
                    x: x.floor() as i32,
                    y: y.floor() as i32,
                };
                // SAFETY: as above.
                let h = unsafe { WindowFromPoint(screen) };
                if !owned_by(h, target) {
                    return Err("off_target_window".into());
                }
                post(
                    h,
                    msg,
                    ((delta as u16) as usize) << 16,
                    background::point_lparam(screen.x, screen.y),
                )?;
            }
            Msg::Key { msg, vk } => {
                let h = match focus {
                    Some(h) => h,
                    None => *focus.insert(focus_window(target)?),
                };
                // SAFETY: a pure mapping call.
                let scan = unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) };
                let extended = keys::EXTENDED_VKS.contains(&vk);
                post(h, msg, vk as usize, background::key_lparam(msg, scan, extended))?;
            }
            Msg::Char { unit } => {
                let h = match focus {
                    Some(h) => h,
                    None => *focus.insert(focus_window(target)?),
                };
                post(h, background::WM_CHAR, unit as usize, 1)?;
            }
            Msg::Sleep { ms } => std::thread::sleep(Duration::from_millis(ms)),
        }
    }
    Ok("pid-events")
}

fn input(r: &Record) -> Option<INPUT> {
    Some(match *r {
        Record::Mouse { dx, dy, data, flags } => INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx,
                    dy,
                    mouseData: data as u32,
                    dwFlags: MOUSE_EVENT_FLAGS(flags),
                    time: 0,
                    dwExtraInfo: EXTRA_INFO,
                },
            },
        },
        Record::Key { vk, scan, flags } => INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(vk),
                    wScan: scan,
                    dwFlags: KEYBD_EVENT_FLAGS(flags),
                    time: 0,
                    dwExtraInfo: EXTRA_INFO,
                },
            },
        },
        Record::Sleep { .. } => return None,
    })
}

/// One SendInput call; returns how many records Windows accepted.
fn send(records: &[Record]) -> usize {
    let inputs: Vec<INPUT> = records.iter().filter_map(input).collect();
    if inputs.is_empty() {
        return records.len();
    }
    // SAFETY: a slice of fully initialized INPUT records.
    unsafe { SendInput(&inputs, size_of::<INPUT>() as i32) as usize }
}

/// The virtual screen and the foreground thread's keyboard layout.
fn screen_and_layout() -> (keys::VirtualScreen, HKL) {
    // SAFETY: system metrics and the foreground thread's layout are plain reads.
    unsafe {
        let screen = [
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        ];
        let thread = GetWindowThreadProcessId(GetForegroundWindow(), None);
        (screen, GetKeyboardLayout(thread))
    }
}

fn layout_fn(layout: HKL) -> impl Fn(char) -> Option<i16> {
    move |c| {
        let mut units = [0u16; 2];
        // SAFETY: VkKeyScanExW is a pure lookup in the layout.
        (c.encode_utf16(&mut units).len() == 1).then(|| unsafe { VkKeyScanExW(units[0], layout) })
    }
}

const MOUSE_HOVER_SETTLE_MS: u64 = 10;
const MOUSE_CLICK_DWELL_MS: u64 = 20;
const DRAG_STEP_COUNT: usize = 8;
const DRAG_STEP_MS: u64 = 10;
const DRAG_MIN_STEP_DIST_PX: f64 = 12.0;

/// Adds realistic Win32 settle delays between real OS cursor move, down, and up
/// events (and interpolates long drags) so Chromium/Electron/WinUI buttons see
/// hover + click frames instead of a single 0 ms batched `SendInput` call.
fn pace_mouse_actions(events: &[PlannedEvent]) -> Vec<PlannedEvent> {
    let mut out = Vec::with_capacity(events.len() * 2);
    let mut held_mouse = false;
    let mut last_pos: Option<(f64, f64)> = None;
    for (idx, ev) in events.iter().enumerate() {
        let next = events.get(idx + 1);
        match *ev {
            PlannedEvent::MouseMove { x, y } => {
                if held_mouse
                    && let Some((sx, sy)) = last_pos
                    && ((x - sx).hypot(y - sy)) >= DRAG_MIN_STEP_DIST_PX
                {
                    for step in 1..=DRAG_STEP_COUNT {
                        let t = step as f64 / DRAG_STEP_COUNT as f64;
                        out.push(PlannedEvent::MouseMove {
                            x: sx + (x - sx) * t,
                            y: sy + (y - sy) * t,
                        });
                        if step < DRAG_STEP_COUNT {
                            out.push(PlannedEvent::Sleep { ms: DRAG_STEP_MS });
                        }
                    }
                } else {
                    out.push(ev.clone());
                }
                last_pos = Some((x, y));
                if matches!(
                    next,
                    Some(PlannedEvent::MouseDown { .. } | PlannedEvent::MouseUp { .. })
                ) {
                    out.push(PlannedEvent::Sleep {
                        ms: MOUSE_HOVER_SETTLE_MS,
                    });
                }
            }
            PlannedEvent::MouseDown { .. } => {
                held_mouse = true;
                out.push(ev.clone());
                if matches!(
                    next,
                    Some(PlannedEvent::MouseUp { .. } | PlannedEvent::MouseMove { .. })
                ) {
                    out.push(PlannedEvent::Sleep {
                        ms: MOUSE_CLICK_DWELL_MS,
                    });
                }
            }
            PlannedEvent::MouseUp { .. } => {
                held_mouse = false;
                out.push(ev.clone());
                if matches!(
                    next,
                    Some(PlannedEvent::MouseDown { .. } | PlannedEvent::MouseUp { .. })
                ) {
                    out.push(PlannedEvent::Sleep {
                        ms: MOUSE_HOVER_SETTLE_MS,
                    });
                }
            }
            _ => out.push(ev.clone()),
        }
    }
    out
}

fn is_alt_f4(events: &[PlannedEvent]) -> bool {
    let mut has_alt = false;
    let mut has_f4 = false;
    for ev in events {
        if let PlannedEvent::KeyDown { key } = ev {
            let k = key.to_ascii_lowercase();
            if matches!(k.as_str(), "alt" | "option" | "rightalt" | "rightoption") {
                has_alt = true;
            } else if k == "f4" {
                has_f4 = true;
            }
        }
    }
    has_alt && has_f4
}

fn is_ctrl_w(events: &[PlannedEvent]) -> bool {
    let mut has_ctrl = false;
    let mut has_w = false;
    let mut has_other_mod = false;
    for ev in events {
        if let PlannedEvent::KeyDown { key } = ev {
            let k = key.to_ascii_lowercase();
            if matches!(k.as_str(), "ctrl" | "control" | "rightctrl" | "rightcontrol") {
                has_ctrl = true;
            } else if k == "w" {
                has_w = true;
            } else if matches!(
                k.as_str(),
                "alt" | "option" | "rightalt" | "rightoption" | "shift" | "rightshift"
            ) {
                has_other_mod = true;
            }
        }
    }
    has_ctrl && has_w && !has_other_mod
}

const CTRL_W_APP_LOCK: std::time::Duration = std::time::Duration::from_secs(3);

fn check_ctrl_w_burst(
    last: Option<(u32, std::time::Instant)>,
    front_pid: u32,
    is_desktop: bool,
    now: std::time::Instant,
) -> Result<(u32, std::time::Instant), &'static str> {
    if is_desktop {
        return Err("refused: desktop is focused (no tab to close)");
    }
    if let Some((prev_pid, prev_at)) = last
        && now.saturating_duration_since(prev_at) <= CTRL_W_APP_LOCK
        && prev_pid != 0
        && front_pid != 0
        && front_pid != prev_pid
    {
        return Err("refused: foreground app changed while closing tabs");
    }
    Ok((front_pid, now))
}

fn wait_foreground_stable() -> HWND {
    // Fast path: return immediately with 0 ms sleep when a real window already has focus.
    // Only poll briefly when Windows is mid-transition (foreground HWND is null).
    for step in 0..5 {
        // SAFETY: plain read of current foreground window.
        let h = unsafe { GetForegroundWindow() };
        if !h.0.is_null() {
            return h;
        }
        if step < 4 {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    HWND::default()
}

fn is_desktop_shell_class(cls: &str) -> bool {
    cls.eq_ignore_ascii_case("Progman")
        || cls.eq_ignore_ascii_case("WorkerW")
        || cls.eq_ignore_ascii_case("Shell_TrayWnd")
        || cls.eq_ignore_ascii_case("Shell_SecondaryTrayWnd")
}

fn is_desktop_hwnd(hwnd: HWND) -> bool {
    if hwnd.0.is_null() {
        return false;
    }
    let mut buf = [0u16; 64];
    // SAFETY: plain Win32 query of an existing HWND's class name into a fixed buffer.
    let n = unsafe { GetClassNameW(hwnd, &mut buf) };
    if n <= 0 {
        return false;
    }
    let cls = String::from_utf16_lossy(&buf[..n as usize]);
    is_desktop_shell_class(&cls)
}

impl WinInput {
    fn drive(&mut self, events: &[PlannedEvent], target: Option<TargetBinding>) -> Result<&'static str, String> {
        // SAFETY: GetAsyncKeyState only reads key state.
        keys::modifier_guard(
            &|vk| unsafe { GetAsyncKeyState(vk as i32) } < 0,
            &keys::held_vks(&self.held),
        )?;
        let mut cursor = POINT::default();
        // SAFETY: plain read of current cursor coordinates.
        unsafe {
            let _ = GetCursorPos(&mut cursor);
        }
        let self_pid = std::process::id();
        let is_self_hwnd = |hwnd: HWND| -> bool {
            if hwnd.0.is_null() {
                return false;
            }
            let mut pid = 0u32;
            // SAFETY: plain query of owning process id for an existing HWND.
            unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
            pid == self_pid
        };
        if let Some(target) = target {
            // Private mode: the pointer and the keys stay on the bound app,
            // as in background mode. Checked before anything is sent.
            // SAFETY: plain read of foreground window.
            let front = unsafe { GetForegroundWindow() };
            let on_target = |x: f64, y: f64| {
                // SAFETY: a plain query; the window is checked against the target.
                owned_by(
                    unsafe {
                        WindowFromPoint(POINT {
                            x: x.floor() as i32,
                            y: y.floor() as i32,
                        })
                    },
                    target,
                )
            };
            keys::require_on_target(
                events,
                (cursor.x as f64, cursor.y as f64),
                &on_target,
                owned_by(front, target),
            )?;
        } else {
            // FullScreen Drive: never send clicks, scrolls, or keystrokes onto Voxis itself.
            let alt_f4 = is_alt_f4(events);
            let ctrl_w = is_ctrl_w(events);
            let front = if alt_f4 || ctrl_w {
                wait_foreground_stable()
            } else {
                // SAFETY: plain read of foreground window.
                unsafe { GetForegroundWindow() }
            };
            let desktop_front = is_desktop_hwnd(front);
            if alt_f4 && desktop_front {
                return Err("refused: desktop is focused (Alt+F4 would open Shut Down Windows)".into());
            }
            if ctrl_w {
                let mut front_pid = 0u32;
                if !front.0.is_null() {
                    // SAFETY: plain query of owning process id for an existing HWND.
                    unsafe { GetWindowThreadProcessId(front, Some(&mut front_pid)) };
                }
                let next = check_ctrl_w_burst(self.last_ctrl_w, front_pid, desktop_front, std::time::Instant::now())?;
                self.last_ctrl_w = Some(next);
            }
            let not_self_at = |x: f64, y: f64| {
                let hwnd = unsafe {
                    WindowFromPoint(POINT {
                        x: x.floor() as i32,
                        y: y.floor() as i32,
                    })
                };
                !is_self_hwnd(hwnd)
            };
            keys::require_on_target(
                events,
                (cursor.x as f64, cursor.y as f64),
                &not_self_at,
                !is_self_hwnd(front),
            )
            .map_err(|e| {
                if e.starts_with("off_target_window") {
                    "off_target_window: refusing input onto Voxis itself".into()
                } else {
                    e
                }
            })?;
        }
        let paced = pace_mouse_actions(events);
        let (screen, front_layout) = screen_and_layout();
        let layout = self.held_layout.for_batch(front_layout);
        // Checked again before each typed character after the first (#939
        // review): Esc, a takeover, a held modifier or another window in
        // front stops the line within one pause.
        let user_input = monitor::user_input_count;
        // SAFETY: GetAsyncKeyState only reads key state.
        let modifiers =
            |held: &Held| keys::modifier_guard(&|vk| unsafe { GetAsyncKeyState(vk as i32) } < 0, &keys::held_vks(held));
        // SAFETY: a plain read.
        let front = || unsafe { GetForegroundWindow() }.0 as isize;
        let on_target = |w: isize| {
            let hwnd = HWND(w as *mut _);
            target.map_or_else(|| !is_self_hwnd(hwnd), |t| owned_by(hwnd, t))
        };
        let mut watch = keys::TypingWatch::new(&user_input, &modifiers, &front, &on_target);
        let driven = keys::drive(
            &paced,
            screen,
            &layout_fn(layout),
            &mut self.held,
            &mut send,
            &mut |ms| std::thread::sleep(Duration::from_millis(ms)),
            &mut |ms, held| {
                std::thread::sleep(Duration::from_millis(ms));
                watch.check(held)
            },
        );
        self.held_layout.after_batch(&self.held, layout);
        driven?;
        Ok("hid-events")
    }
}

impl Input for WinInput {
    fn name(&self) -> &'static str {
        "win32"
    }

    fn post(
        &mut self,
        events: &[PlannedEvent],
        mode: Mode,
        target: Option<TargetBinding>,
    ) -> Result<&'static str, String> {
        match mode {
            Mode::Background => background(events, target.ok_or("no_target_app")?),
            Mode::Drive => self.drive(events, target),
            Mode::DryRun | Mode::Guide => Err("bad_command: nothing is posted in this mode".into()),
        }
    }

    fn held(&self) -> Vec<String> {
        self.held.names()
    }

    fn release_all(&mut self) -> Result<Vec<String>, String> {
        self.release_with(keys::release_records)
    }

    fn let_go(&mut self) -> Result<Vec<String>, String> {
        self.release_with(keys::let_go_records)
    }
}

type Records = fn(&Held, keys::VirtualScreen, &dyn Fn(char) -> Option<i16>) -> Vec<keys::Record>;

impl WinInput {
    fn release_with(&mut self, records_for: Records) -> Result<Vec<String>, String> {
        if self.held.is_empty() {
            return Ok(Vec::new());
        }
        let names = self.held.names();
        let (screen, front_layout) = screen_and_layout();
        let layout = self.held_layout.for_release(front_layout);
        let records = records_for(&self.held, screen, &layout_fn(layout));
        // Forget them either way: retrying a blocked release would only repeat.
        self.held.clear();
        if send(&records) < records.len() {
            return Err(format!("input: Windows blocked releasing {}", names.join(", ")));
        }
        Ok(names)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pace_mouse_actions_adds_hover_dwell_and_drag_steps_without_touching_text() {
        use voxis_client_core::lines::Button;
        let text = [PlannedEvent::Unicode { text: "hi".into() }];
        assert_eq!(pace_mouse_actions(&text), text);

        let click = pace_mouse_actions(&[
            PlannedEvent::MouseMove { x: 100.0, y: 200.0 },
            PlannedEvent::MouseDown { button: Button::Left },
            PlannedEvent::MouseUp { button: Button::Left },
        ]);
        assert_eq!(
            click,
            vec![
                PlannedEvent::MouseMove { x: 100.0, y: 200.0 },
                PlannedEvent::Sleep {
                    ms: MOUSE_HOVER_SETTLE_MS
                },
                PlannedEvent::MouseDown { button: Button::Left },
                PlannedEvent::Sleep {
                    ms: MOUSE_CLICK_DWELL_MS
                },
                PlannedEvent::MouseUp { button: Button::Left },
            ]
        );

        let drag = pace_mouse_actions(&[
            PlannedEvent::MouseMove { x: 0.0, y: 0.0 },
            PlannedEvent::MouseDown { button: Button::Left },
            PlannedEvent::MouseMove { x: 100.0, y: 0.0 },
            PlannedEvent::MouseUp { button: Button::Left },
        ]);
        let moves: Vec<_> = drag
            .iter()
            .filter_map(|e| match *e {
                PlannedEvent::MouseMove { x, y } => Some((x, y)),
                _ => None,
            })
            .collect();
        assert_eq!(moves.len(), 1 + DRAG_STEP_COUNT);
        assert_eq!(moves.last(), Some(&(100.0, 0.0)));
    }

    #[test]
    fn alt_f4_desktop_guard_detects_combo_and_shell_classes() {
        assert!(is_alt_f4(&[
            PlannedEvent::KeyDown { key: "option".into() },
            PlannedEvent::KeyDown { key: "f4".into() },
        ]));
        assert!(is_alt_f4(&[
            PlannedEvent::KeyDown { key: "alt".into() },
            PlannedEvent::KeyDown { key: "F4".into() },
        ]));
        assert!(!is_alt_f4(&[
            PlannedEvent::KeyDown { key: "control".into() },
            PlannedEvent::KeyDown { key: "w".into() },
        ]));
        assert!(is_desktop_shell_class("Progman"));
        assert!(is_desktop_shell_class("WorkerW"));
        assert!(is_desktop_shell_class("Shell_TrayWnd"));
        assert!(!is_desktop_shell_class("Chrome_WidgetWin_1"));
    }

    #[test]
    fn ctrl_w_burst_locks_to_initial_app_pid_and_blocks_desktop() {
        assert!(is_ctrl_w(&[
            PlannedEvent::KeyDown { key: "control".into() },
            PlannedEvent::KeyDown { key: "w".into() },
        ]));
        assert!(!is_ctrl_w(&[
            PlannedEvent::KeyDown { key: "control".into() },
            PlannedEvent::KeyDown { key: "shift".into() },
            PlannedEvent::KeyDown { key: "w".into() },
        ]));

        let t0 = std::time::Instant::now();
        let locked = check_ctrl_w_burst(None, 1001, false, t0).expect("first brave tab close");
        // Same app PID continues cleanly and refreshes lock timestamp.
        let t1 = t0 + std::time::Duration::from_millis(400);
        let refreshed = check_ctrl_w_burst(Some(locked), 1001, false, t1).expect("second brave tab close");
        // Focus shifts to another app (e.g. IDE behind Brave) within lock window -> refused.
        let t2 = t1 + std::time::Duration::from_millis(200);
        assert!(check_ctrl_w_burst(Some(refreshed), 2002, false, t2).is_err());
        // Desktop focus -> refused.
        assert!(check_ctrl_w_burst(None, 3003, true, t2).is_err());
        // After lock window expires, a fresh user command on another app succeeds.
        let t3 = t1 + CTRL_W_APP_LOCK + std::time::Duration::from_millis(100);
        assert!(check_ctrl_w_burst(Some(refreshed), 2002, false, t3).is_ok());
    }
}
