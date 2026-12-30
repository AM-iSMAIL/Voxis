//! Low-level keyboard and mouse hook data to the core's user events, pure.
//! The real monitor (`win::monitor`) installs WH_KEYBOARD_LL and WH_MOUSE_LL
//! on a thread of its own, never swallows an event (always CallNextHookEx),
//! and feeds these to the session: Esc twice stops everything, other user
//! input while the agent works takes over.
//!
//! The agent's own SendInput records carry `EVENT_TAG` in dwExtraInfo, so the
//! arbiter ignores them. Input injected by any other program has another tag
//! and counts as the user's, which is the safe side. Background mode posts
//! window messages that never pass through these hooks.

use voxis_client_core::safety::{UserEvent, UserEventKind};

pub const WM_KEYDOWN: u32 = 0x0100;
pub const WM_KEYUP: u32 = 0x0101;
pub const WM_SYSKEYDOWN: u32 = 0x0104;
pub const WM_SYSKEYUP: u32 = 0x0105;
pub const WM_MOUSEMOVE: u32 = 0x0200;
pub const WM_LBUTTONDOWN: u32 = 0x0201;
pub const WM_LBUTTONUP: u32 = 0x0202;
pub const WM_RBUTTONDOWN: u32 = 0x0204;
pub const WM_RBUTTONUP: u32 = 0x0205;
pub const WM_MBUTTONDOWN: u32 = 0x0207;
pub const WM_MBUTTONUP: u32 = 0x0208;
pub const WM_MOUSEWHEEL: u32 = 0x020A;
pub const WM_XBUTTONDOWN: u32 = 0x020B;
pub const WM_XBUTTONUP: u32 = 0x020C;
pub const WM_MOUSEHWHEEL: u32 = 0x020E;
pub const VK_ESCAPE: u32 = 0x1B;
pub const VK_SPACE: u32 = 0x20;
pub const VK_SHIFT: u32 = 0x10;
pub const VK_CONTROL: u32 = 0x11;
pub const VK_MENU: u32 = 0x12;
pub const VK_LWIN: u32 = 0x5B;
pub const VK_RWIN: u32 = 0x5C;
pub const VK_LSHIFT: u32 = 0xA0;
pub const VK_RSHIFT: u32 = 0xA1;
pub const VK_LCONTROL: u32 = 0xA2;
pub const VK_RCONTROL: u32 = 0xA3;
pub const VK_LMENU: u32 = 0xA4;
pub const VK_RMENU: u32 = 0xA5;

pub mod mods {
    pub const NONE: u8 = 0;
    pub const CTRL: u8 = 1 << 0;
    pub const ALT: u8 = 1 << 1;
    pub const SHIFT: u8 = 1 << 2;
    pub const WIN: u8 = 1 << 3;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HotkeySpec {
    pub vk: u32,
    pub modifiers: u8,
}

impl HotkeySpec {
    pub const fn new(vk: u32, modifiers: u8) -> Self {
        HotkeySpec { vk, modifiers }
    }

    pub fn parse(text: &str) -> Result<Self, String> {
        let mut modifiers = 0u8;
        let mut key_part: Option<&str> = None;
        for raw in text.split('+') {
            let token = raw.trim();
            if token.is_empty() {
                return Err(format!("empty token in hotkey {text:?}"));
            }
            match token.to_ascii_lowercase().as_str() {
                "ctrl" | "control" => modifiers |= mods::CTRL,
                "alt" | "option" | "menu" => modifiers |= mods::ALT,
                "shift" => modifiers |= mods::SHIFT,
                "win" | "cmd" | "super" => modifiers |= mods::WIN,
                _ => {
                    if key_part.is_some() {
                        return Err(format!("multiple main keys in hotkey {text:?}"));
                    }
                    key_part = Some(token);
                }
            }
        }
        let main = key_part.ok_or_else(|| format!("missing key in hotkey {text:?}"))?;
        let vk = match main.to_ascii_lowercase().as_str() {
            "space" => VK_SPACE,
            "esc" | "escape" => VK_ESCAPE,
            "rctrl" | "rightcontrol" => VK_RCONTROL,
            "lctrl" | "leftcontrol" => VK_LCONTROL,
            "ralt" | "rightalt" | "rightoption" => VK_RMENU,
            "lalt" | "leftalt" | "leftoption" => VK_LMENU,
            "rshift" | "rightshift" => VK_RSHIFT,
            "lshift" | "leftshift" => VK_LSHIFT,
            "rwin" | "rightcmd" => VK_RWIN,
            "lwin" | "leftcmd" => VK_LWIN,
            "return" | "enter" => 0x0D,
            "tab" => 0x09,
            "backspace" | "delete" => 0x08,
            other => match crate::keys::virtual_key(other)? {
                crate::keys::Vk::Code(code) => code as u32,
                crate::keys::Vk::NeedsLayout(c) => return Err(format!("layout key {c:?} cannot be a global hotkey")),
            },
        };
        Ok(HotkeySpec { vk, modifiers })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HotkeyBindings {
    /// Push-to-talk hold/release shortcut (default: `Ctrl+Alt+Space` or `Alt+Space` -> `Ctrl+Space`? `Ctrl+Space` avoids IME/system menu!).
    pub talk: Option<HotkeySpec>,
    /// Open command box shortcut (`Ctrl+Shift+Space`).
    pub open: Option<HotkeySpec>,
    /// Immediate stop shortcut (`Ctrl+Shift+Escape`).
    pub stop: Option<HotkeySpec>,
}

impl Default for HotkeyBindings {
    fn default() -> Self {
        HotkeyBindings {
            talk: Some(HotkeySpec::new(VK_SPACE, mods::CTRL | mods::ALT)),
            open: Some(HotkeySpec::new(VK_SPACE, mods::CTRL | mods::SHIFT)),
            stop: Some(HotkeySpec::new(VK_ESCAPE, mods::CTRL | mods::SHIFT)),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotkeyAction {
    Talk,
    Open,
    Stop,
    ClearDrawings,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotkeyEvent {
    Pressed(HotkeyAction),
    Released(HotkeyAction),
}

/// Tracks live user modifier state and global hotkey press/release edges from
/// low-level keyboard hook events (ignoring agent-injected `EVENT_TAG`).
#[derive(Debug, Clone)]
pub struct HotkeyTracker {
    bindings: HotkeyBindings,
    lctrl: bool,
    rctrl: bool,
    lalt: bool,
    ralt: bool,
    lshift: bool,
    rshift: bool,
    lwin: bool,
    rwin: bool,
    talk_held: bool,
    open_held: bool,
    stop_held: bool,
    drawings_visible: bool,
}

impl Default for HotkeyTracker {
    fn default() -> Self {
        Self::new(HotkeyBindings::default())
    }
}

impl HotkeyTracker {
    pub fn new(bindings: HotkeyBindings) -> Self {
        HotkeyTracker {
            bindings,
            lctrl: false,
            rctrl: false,
            lalt: false,
            ralt: false,
            lshift: false,
            rshift: false,
            lwin: false,
            rwin: false,
            talk_held: false,
            open_held: false,
            stop_held: false,
            drawings_visible: false,
        }
    }

    pub fn set_bindings(&mut self, bindings: HotkeyBindings) {
        self.bindings = bindings;
        self.talk_held = false;
        self.open_held = false;
        self.stop_held = false;
    }

    pub fn set_drawings_visible(&mut self, visible: bool) {
        self.drawings_visible = visible;
    }

    pub fn drawings_visible(&self) -> bool {
        self.drawings_visible
    }

    pub fn modifiers(&self) -> u8 {
        let mut m = 0u8;
        if self.lctrl || self.rctrl {
            m |= mods::CTRL;
        }
        if self.lalt || self.ralt {
            m |= mods::ALT;
        }
        if self.lshift || self.rshift {
            m |= mods::SHIFT;
        }
        if self.lwin || self.rwin {
            m |= mods::WIN;
        }
        m
    }

    fn update_modifier(&mut self, vk: u32, down: bool) {
        match vk {
            VK_LCONTROL => self.lctrl = down,
            VK_RCONTROL => self.rctrl = down,
            VK_CONTROL => {
                self.lctrl = down;
                if !down {
                    self.rctrl = false;
                }
            }
            VK_LMENU => self.lalt = down,
            VK_RMENU => self.ralt = down,
            VK_MENU => {
                self.lalt = down;
                if !down {
                    self.ralt = false;
                }
            }
            VK_LSHIFT => self.lshift = down,
            VK_RSHIFT => self.rshift = down,
            VK_SHIFT => {
                self.lshift = down;
                if !down {
                    self.rshift = false;
                }
            }
            VK_LWIN => self.lwin = down,
            VK_RWIN => self.rwin = down,
            _ => {}
        }
    }

    /// Process one `WH_KEYBOARD_LL` event; returns zero or more hotkey edge events.
    pub fn on_key(&mut self, wparam: u32, vk: u32, extra: usize) -> Vec<HotkeyEvent> {
        if extra as i64 == voxis_client_core::safety::EVENT_TAG {
            return Vec::new();
        }
        let down = match wparam {
            WM_KEYDOWN | WM_SYSKEYDOWN => true,
            WM_KEYUP | WM_SYSKEYUP => false,
            _ => return Vec::new(),
        };
        let was_down_mod = self.modifiers();
        self.update_modifier(vk, down);
        let cur_mods = self.modifiers();
        let mut events = Vec::new();

        // Single-Esc clear drawings (when drawings visible and not a held modifier chord).
        if down && vk == VK_ESCAPE && self.drawings_visible && cur_mods == 0 {
            events.push(HotkeyEvent::Pressed(HotkeyAction::ClearDrawings));
        }

        let bindings = [
            (HotkeyAction::Talk, self.bindings.talk),
            (HotkeyAction::Open, self.bindings.open),
            (HotkeyAction::Stop, self.bindings.stop),
        ];
        for (action, spec_opt) in bindings {
            let Some(spec) = spec_opt else {
                continue;
            };
            let held = match action {
                HotkeyAction::Talk => &mut self.talk_held,
                HotkeyAction::Open => &mut self.open_held,
                HotkeyAction::Stop => &mut self.stop_held,
                HotkeyAction::ClearDrawings => unreachable!(),
            };
            if down {
                let mods_match = (cur_mods & spec.modifiers) == spec.modifiers;
                if vk == spec.vk && mods_match && !*held {
                    *held = true;
                    events.push(HotkeyEvent::Pressed(action));
                }
            } else if *held {
                let released_main = vk == spec.vk;
                let lost_modifier = spec.modifiers != 0
                    && (cur_mods & spec.modifiers) != spec.modifiers
                    && (was_down_mod & spec.modifiers) == spec.modifiers;
                if released_main || lost_modifier {
                    *held = false;
                    events.push(HotkeyEvent::Released(action));
                }
            }
        }
        events
    }
}

/// What a GetMessageW return value means for a message loop: a message to
/// dispatch (non-zero), WM_QUIT (0), or an error (-1). Treating -1 as a
/// message, as `BOOL::as_bool` does, spins the loop forever.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pumped {
    Message,
    Quit,
    Failed,
}

pub fn pumped(get_message: i32) -> Pumped {
    match get_message {
        0 => Pumped::Quit,
        -1 => Pumped::Failed,
        _ => Pumped::Message,
    }
}

/// When the hook thread dies, Esc twice can no longer be seen: the session
/// stops as if the user pressed it (fail-safe), and the run ends.
pub fn hooks_lost(t: f64) -> [UserEvent; 2] {
    let esc = |t| UserEvent {
        kind: UserEventKind::KeyDown { escape: true },
        tag: 0,
        t,
    };
    [esc(t), esc(t + 0.01)]
}

/// Input that stops a typed line in drive mode: a key or button press or a
/// scroll by the user, not the agent's own tagged input. Releases and plain
/// pointer moves do not count.
pub fn counts_as_user_input(e: &UserEvent) -> bool {
    e.tag != voxis_client_core::safety::EVENT_TAG
        && matches!(
            e.kind,
            UserEventKind::KeyDown { .. } | UserEventKind::MouseDown | UserEventKind::Scroll
        )
}

/// KBDLLHOOKSTRUCT fields to an event. `extra` is dwExtraInfo.
pub fn keyboard(wparam: u32, vk: u32, extra: usize, t: f64) -> Option<UserEvent> {
    let kind = match wparam {
        WM_KEYDOWN | WM_SYSKEYDOWN => UserEventKind::KeyDown {
            escape: vk == VK_ESCAPE,
        },
        WM_KEYUP | WM_SYSKEYUP => UserEventKind::KeyUp,
        _ => return None,
    };
    Some(UserEvent {
        kind,
        tag: extra as i64,
        t,
    })
}

/// MSLLHOOKSTRUCT fields to an event. `extra` is dwExtraInfo.
pub fn mouse(wparam: u32, extra: usize, t: f64) -> Option<UserEvent> {
    let kind = match wparam {
        WM_MOUSEMOVE => UserEventKind::MouseMove,
        WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN => UserEventKind::MouseDown,
        WM_LBUTTONUP | WM_RBUTTONUP | WM_MBUTTONUP | WM_XBUTTONUP => UserEventKind::MouseUp,
        WM_MOUSEWHEEL | WM_MOUSEHWHEEL => UserEventKind::Scroll,
        _ => return None,
    };
    Some(UserEvent {
        kind,
        tag: extra as i64,
        t,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::EXTRA_INFO;
    use voxis_client_core::safety::{Decision, InputArbiter};

    #[test]
    fn user_escape_twice_kills_and_agent_input_is_ignored() {
        let mut a = InputArbiter::new();
        let esc = |t| keyboard(WM_KEYDOWN, VK_ESCAPE, 0, t).unwrap();
        assert_eq!(a.observe(esc(0.0), true), Decision::Interrupt);
        assert_eq!(a.observe(esc(0.4), true), Decision::KillAll);
        // The agent's own Esc (tagged) never counts toward Esc twice.
        let mut a = InputArbiter::new();
        let ours = |t| keyboard(WM_KEYDOWN, VK_ESCAPE, EXTRA_INFO, t).unwrap();
        assert_eq!(a.observe(ours(0.0), true), Decision::Ignore);
        assert_eq!(a.observe(ours(0.1), true), Decision::Ignore);
        assert!(!a.kill.stopped());
    }

    #[test]
    fn a_failed_message_loop_stops_instead_of_spinning() {
        assert_eq!(pumped(1), Pumped::Message);
        assert_eq!(pumped(0), Pumped::Quit);
        assert_eq!(pumped(-1), Pumped::Failed, "-1 is an error, not a message");
        let mut a = InputArbiter::new();
        let d: Vec<Decision> = hooks_lost(5.0).into_iter().map(|e| a.observe(e, false)).collect();
        assert_eq!(d.last(), Some(&Decision::KillAll), "losing the hooks stops the session");
    }

    #[test]
    fn user_clicks_take_over_and_unknown_messages_are_skipped() {
        let mut a = InputArbiter::new();
        assert_eq!(
            a.observe(mouse(WM_LBUTTONDOWN, 0, 1.0).unwrap(), true),
            Decision::Interrupt
        );
        assert_eq!(
            a.observe(mouse(WM_LBUTTONDOWN, EXTRA_INFO, 1.1).unwrap(), true),
            Decision::Ignore
        );
        assert_eq!(
            keyboard(WM_SYSKEYDOWN, 0x12, 0, 0.0).unwrap().kind,
            UserEventKind::KeyDown { escape: false }
        );
        assert_eq!(mouse(WM_MOUSEHWHEEL, 0, 0.0).unwrap().kind, UserEventKind::Scroll);
        assert!(mouse(0x0999, 0, 0.0).is_none());
        assert!(keyboard(0x0999, VK_ESCAPE, 0, 0.0).is_none());
    }

    #[test]
    fn only_the_users_presses_and_scrolls_stop_a_typed_line() {
        let user = |e: Option<UserEvent>| counts_as_user_input(&e.unwrap());
        assert!(user(keyboard(WM_KEYDOWN, VK_ESCAPE, 0, 0.0)));
        assert!(user(keyboard(WM_SYSKEYDOWN, 0x12, 0, 0.0)));
        assert!(user(mouse(WM_RBUTTONDOWN, 0, 0.0)));
        assert!(user(mouse(WM_MOUSEWHEEL, 0, 0.0)));
        // The agent's own typing is tagged and never stops itself.
        assert!(!user(keyboard(WM_KEYDOWN, 0x41, EXTRA_INFO, 0.0)));
        assert!(!user(mouse(WM_LBUTTONDOWN, EXTRA_INFO, 0.0)));
        // Releases and a bumped mouse do not count.
        assert!(!user(keyboard(WM_KEYUP, 0x10, 0, 0.0)));
        assert!(!user(mouse(WM_LBUTTONUP, 0, 0.0)));
        assert!(!user(mouse(WM_MOUSEMOVE, 0, 0.0)));
    }

    #[test]
    fn global_hotkeys_track_press_release_repeat_and_esc_drawings_clear() {
        let bindings = HotkeyBindings {
            talk: Some(HotkeySpec::parse("ctrl+space").unwrap()),
            open: Some(HotkeySpec::parse("alt+o").unwrap()),
            stop: Some(HotkeySpec::parse("f9").unwrap()),
        };
        let mut t = HotkeyTracker::new(bindings);
        // Ctrl down, Space down -> Pressed(Talk); repeat Space -> empty; release Ctrl -> Released(Talk)
        assert!(t.on_key(WM_KEYDOWN, VK_LCONTROL, 0).is_empty());
        assert_eq!(
            t.on_key(WM_KEYDOWN, VK_SPACE, 0),
            vec![HotkeyEvent::Pressed(HotkeyAction::Talk)]
        );
        assert!(t.on_key(WM_KEYDOWN, VK_SPACE, 0).is_empty(), "auto-repeat ignored");
        assert_eq!(
            t.on_key(WM_KEYUP, VK_LCONTROL, 0),
            vec![HotkeyEvent::Released(HotkeyAction::Talk)]
        );
        assert!(t.on_key(WM_KEYUP, VK_SPACE, 0).is_empty());

        // Agent's own tagged key never triggers hotkeys.
        assert!(t.on_key(WM_KEYDOWN, 0x78, EXTRA_INFO).is_empty());
        // Real F9 down/up triggers Stop.
        assert_eq!(
            t.on_key(WM_KEYDOWN, 0x78, 0),
            vec![HotkeyEvent::Pressed(HotkeyAction::Stop)]
        );
        assert_eq!(
            t.on_key(WM_KEYUP, 0x78, 0),
            vec![HotkeyEvent::Released(HotkeyAction::Stop)]
        );

        // Single-Esc clears drawings only when visible.
        assert!(t.on_key(WM_KEYDOWN, VK_ESCAPE, 0).is_empty());
        assert!(t.on_key(WM_KEYUP, VK_ESCAPE, 0).is_empty());
        t.set_drawings_visible(true);
        assert_eq!(
            t.on_key(WM_KEYDOWN, VK_ESCAPE, 0),
            vec![HotkeyEvent::Pressed(HotkeyAction::ClearDrawings)]
        );
    }
}
