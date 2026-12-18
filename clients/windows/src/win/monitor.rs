//! The user-input monitor: WH_KEYBOARD_LL and WH_MOUSE_LL on a thread of its
//! own with a message loop. Every event is passed on (CallNextHookEx); a copy
//! goes to the session through a channel, via [`crate::hooks`]. Esc twice
//! stops everything; other user input while the agent works takes over.
//!
//! Supports multiple sequential `start()` -> `drop()` lifecycles and global
//! hotkey edge subscriptions (`talk`, `open`, `stop`, single-Esc drawing clear).

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use voxis_client_core::safety::UserEvent;
use windows::Win32::Foundation::{HINSTANCE, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetMessageW, HC_ACTION, KBDLLHOOKSTRUCT, MSG, MSLLHOOKSTRUCT, PostThreadMessageW,
    SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_QUIT,
};

use crate::hooks::{self, HotkeyBindings, HotkeyEvent, HotkeyTracker, Pumped};

static USER_SINK: Mutex<Option<Sender<UserEvent>>> = Mutex::new(None);
static ACTIVE: Mutex<bool> = Mutex::new(false);

struct HotkeySink {
    tracker: Option<HotkeyTracker>,
    tx: Option<Sender<HotkeyEvent>>,
}

impl HotkeySink {
    const fn empty() -> Self {
        HotkeySink {
            tracker: None,
            tx: None,
        }
    }
}

static HOTKEY_SINK: Mutex<HotkeySink> = Mutex::new(HotkeySink::empty());

/// Set when GetMessageW fails on the hook thread (the hooks are gone).
static LOST: AtomicBool = AtomicBool::new(false);
static CLOCK: OnceLock<Instant> = OnceLock::new();

fn now() -> f64 {
    CLOCK.get_or_init(Instant::now).elapsed().as_secs_f64()
}

/// Key or button presses and scrolls by the user (not the agent's own
/// tagged input), counted on the hook thread. Drive mode reads it between
/// typed characters to stop a long line at once (`keys::TypingWatch`); the
/// events still go to the session, which decides Esc twice or a takeover.
static USER_INPUT: AtomicU64 = AtomicU64::new(0);

/// The user-input count; `u64::MAX` once the hooks are lost (Esc twice can
/// no longer be seen, so typing stops).
pub fn user_input_count() -> u64 {
    if LOST.load(Ordering::SeqCst) {
        return u64::MAX;
    }
    USER_INPUT.load(Ordering::SeqCst)
}

fn forward(e: Option<UserEvent>) {
    if let Some(e) = &e
        && hooks::counts_as_user_input(e)
    {
        USER_INPUT.fetch_add(1, Ordering::SeqCst);
    }
    if let Some(e) = e
        && let Ok(guard) = USER_SINK.lock()
        && let Some(tx) = guard.as_ref()
    {
        let _ = tx.send(e);
    }
}

fn forward_hotkey(wparam: u32, vk: u32, extra: usize) {
    if let Ok(mut guard) = HOTKEY_SINK.lock() {
        let state = &mut *guard;
        if let (Some(tracker), Some(tx)) = (state.tracker.as_mut(), state.tx.as_ref()) {
            for ev in tracker.on_key(wparam, vk, extra) {
                let _ = tx.send(ev);
            }
        }
    }
}

unsafe extern "system" fn keyboard(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        // SAFETY: for HC_ACTION, lparam points to a KBDLLHOOKSTRUCT.
        let k = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        let msg = wparam.0 as u32;
        forward(hooks::keyboard(msg, k.vkCode, k.dwExtraInfo, now()));
        forward_hotkey(msg, k.vkCode, k.dwExtraInfo);
    }
    // SAFETY: always pass the event on; the monitor never swallows input.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

unsafe extern "system" fn mouse(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        // SAFETY: for HC_ACTION, lparam points to an MSLLHOOKSTRUCT.
        let m = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
        forward(hooks::mouse(wparam.0 as u32, m.dwExtraInfo, now()));
    }
    // SAFETY: as above.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

pub struct Monitor {
    rx: Receiver<UserEvent>,
    thread: u32,
    handle: Option<JoinHandle<()>>,
}

impl Monitor {
    /// Install both hooks. Restartable across sequential `start()` -> `drop()` lifecycles.
    pub fn start() -> Result<Monitor, String> {
        let mut active = ACTIVE.lock().map_err(|_| "monitor: state poisoned")?;
        if *active {
            return Err("monitor: already active".into());
        }
        *active = true;
        drop(active);

        let result = Self::start_inner();
        if result.is_err() {
            if let Ok(mut g) = USER_SINK.lock() {
                *g = None;
            }
            if let Ok(mut g) = HOTKEY_SINK.lock() {
                g.tracker = None;
                g.tx = None;
            }
            if let Ok(mut a) = ACTIVE.lock() {
                *a = false;
            }
        }
        result
    }

    /// Install both hooks and immediately subscribe to global hotkey edges.
    pub fn start_with_hotkeys(bindings: HotkeyBindings) -> Result<(Monitor, Receiver<HotkeyEvent>), String> {
        let monitor = Self::start()?;
        let rx = monitor.subscribe_hotkeys(bindings)?;
        Ok((monitor, rx))
    }

    fn start_inner() -> Result<Monitor, String> {
        LOST.store(false, Ordering::SeqCst);
        USER_INPUT.store(0, Ordering::SeqCst);
        let (tx, rx) = channel();
        *USER_SINK.lock().map_err(|_| "monitor: poisoned")? = Some(tx);
        now();
        let (ready_tx, ready_rx) = channel::<Result<u32, String>>();
        let handle = std::thread::Builder::new()
            .name("voxis-input-monitor".into())
            .spawn(move || {
                // SAFETY: hooks are installed and removed on this thread, which
                // runs the message loop they need.
                unsafe {
                    let module = GetModuleHandleW(None).ok().map(|m| HINSTANCE(m.0));
                    let kb = SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard), module, 0);
                    let ms = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse), module, 0);
                    let (kb, ms) = match (kb, ms) {
                        (Ok(kb), Ok(ms)) => (kb, ms),
                        (kb, ms) => {
                            if let Ok(h) = kb {
                                let _ = UnhookWindowsHookEx(h);
                            }
                            if let Ok(h) = ms {
                                let _ = UnhookWindowsHookEx(h);
                            }
                            let _ = ready_tx.send(Err("monitor: cannot install the low-level hooks".into()));
                            return;
                        }
                    };
                    let _ = ready_tx.send(Ok(GetCurrentThreadId()));
                    let mut msg = MSG::default();
                    loop {
                        match hooks::pumped(GetMessageW(&mut msg, None, 0, 0).0) {
                            Pumped::Message => {
                                let _ = TranslateMessage(&msg);
                                DispatchMessageW(&msg);
                            }
                            Pumped::Quit => break,
                            Pumped::Failed => {
                                // Never spin on -1: end the loop and stop the session.
                                LOST.store(true, Ordering::SeqCst);
                                break;
                            }
                        }
                    }
                    let _ = UnhookWindowsHookEx(kb);
                    let _ = UnhookWindowsHookEx(ms);
                }
            })
            .map_err(|e| format!("monitor: {e}"))?;
        let thread = match ready_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(id)) => id,
            Ok(Err(e)) => {
                let _ = handle.join();
                return Err(e);
            }
            Err(_) => {
                let _ = handle.join();
                return Err("monitor: hook thread did not start".into());
            }
        };
        Ok(Monitor {
            rx,
            thread,
            handle: Some(handle),
        })
    }

    /// Subscribe to global hotkey press/release edges (talk, open, stop, clear drawings).
    pub fn subscribe_hotkeys(&self, bindings: HotkeyBindings) -> Result<Receiver<HotkeyEvent>, String> {
        let (tx, rx) = channel();
        let mut guard = HOTKEY_SINK.lock().map_err(|_| "monitor: hotkey state poisoned")?;
        let drawings_visible = guard.tracker.as_ref().is_some_and(HotkeyTracker::drawings_visible);
        let mut tracker = HotkeyTracker::new(bindings);
        tracker.set_drawings_visible(drawings_visible);
        guard.tracker = Some(tracker);
        guard.tx = Some(tx);
        Ok(rx)
    }

    /// Replace active hotkey bindings without recreating the hook thread.
    pub fn set_hotkey_bindings(&self, bindings: HotkeyBindings) -> Result<(), String> {
        let mut guard = HOTKEY_SINK.lock().map_err(|_| "monitor: hotkey state poisoned")?;
        if let Some(tracker) = guard.tracker.as_mut() {
            tracker.set_bindings(bindings);
        } else {
            guard.tracker = Some(HotkeyTracker::new(bindings));
        }
        Ok(())
    }

    /// Inform the hotkey tracker whether drawings are currently visible (for single-Esc clear).
    pub fn set_drawings_visible(&self, visible: bool) {
        if let Ok(mut guard) = HOTKEY_SINK.lock()
            && let Some(tracker) = guard.tracker.as_mut()
        {
            tracker.set_drawings_visible(visible);
        }
    }

    /// Everything the user did since the last call. If the hook thread died,
    /// Esc twice can no longer be seen: report it as pressed (fail-safe).
    pub fn drain(&self) -> Vec<UserEvent> {
        let mut events: Vec<UserEvent> = self.rx.try_iter().collect();
        if LOST.swap(false, Ordering::SeqCst) {
            events.extend(hooks::hooks_lost(now()));
        }
        events
    }
}

impl Drop for Monitor {
    fn drop(&mut self) {
        if let Ok(mut g) = USER_SINK.lock() {
            *g = None;
        }
        if let Ok(mut g) = HOTKEY_SINK.lock() {
            g.tracker = None;
            g.tx = None;
        }
        // SAFETY: ends the hook thread's message loop; it unhooks itself.
        unsafe {
            let _ = PostThreadMessageW(self.thread, WM_QUIT, WPARAM(0), LPARAM(0));
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
        if let Ok(mut active) = ACTIVE.lock() {
            *active = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn monitor_can_start_drop_and_restart_sequentially() {
        let m1 = Monitor::start().unwrap();
        let rx1 = m1.subscribe_hotkeys(HotkeyBindings::default()).unwrap();
        m1.set_drawings_visible(true);
        assert!(rx1.try_recv().is_err());
        drop(m1);

        let (m2, _rx2) = Monitor::start_with_hotkeys(HotkeyBindings::default()).unwrap();
        assert_eq!(user_input_count(), 0);
        drop(m2);
    }
}
