//! One client session with the brain: send frames and element tables, run the
//! brain's commands through the mode gate, answer confirmations and queries.
//!
//! Defaults are the safe ones: dry-run mode (plan, post nothing), full-screen
//! capture unless the user picks Private mode, confirmations denied by a
//! client without UI, Esc twice stops everything.

use std::collections::{HashSet, VecDeque};
use std::io::{BufRead, IsTerminal, Write};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::{Value, json};

use crate::backend::{AxAction, Backends};
use crate::lines::{self, DrawCommand, DrawShape, Line};
use crate::media::{self, MediaKind};
use crate::owner;
use crate::plan::{self, Mapping, PlannedEvent};
use crate::privacy::{self, CaptureScope, FrameGuard, TargetBinding};
use crate::protocol::*;
use crate::safety::{self, ConfirmPolicy, Decision, InputArbiter, PointerTolerance, UserEvent};
use crate::transport::{Incoming, Transport};

pub const MAX_MEMORY_CHARS: usize = 2_000;
pub const MAX_CLIPBOARD_PNG_BYTES: usize = 12 * 1024 * 1024;
const SEEN_CMDS_CAPACITY: usize = 512;
const MAX_FALLBACK_AUDIO_BYTES: usize = 24_000 * 2 * 30;
const MAX_LOG_ENTRIES: usize = 512;
const MAX_EVENT_HISTORY: usize = 256;
const MAX_SAFETY_EVENTS: usize = 512;

fn push_bounded<T>(buf: &mut VecDeque<T>, item: T, cap: usize) {
    while buf.len() >= cap {
        buf.pop_front();
    }
    buf.push_back(item);
}

fn push_safety_bounded(buf: &mut VecDeque<(SafetyEvent, bool)>, item: (SafetyEvent, bool), cap: usize) {
    while buf.len() >= cap {
        // Keep important safety refusals/confirmations/withdrawals ahead of routine started/allow items.
        if let Some(idx) = buf.iter().position(|(ev, _finished)| {
            ev.withdrawn != Some(true) && matches!(ev.outcome, None | Some(SafetyOutcome::Allow))
        }) {
            buf.remove(idx);
        } else {
            buf.pop_front();
        }
    }
    buf.push_back(item);
}

#[derive(Debug, Clone)]
pub struct ClientConfig {
    /// `client` in session.create, e.g. "voxis-windows/0.2".
    pub client_name: String,
    pub mode: Mode,
    pub scope: CaptureScope,
    pub drive_consent: bool,
    pub confirm: ConfirmPolicy,
    /// `platform` in session.create (macos, windows, linux): the brain plans
    /// ctrl shortcuts on Windows and Linux. From the client name by default.
    pub platform: Option<String>,
    /// The token the launcher started the brain with. Set: `start` sends
    /// the owner proof and fails unless the brain proves the same token, so
    /// nothing is captured for a program that only holds the port.
    pub owner_token: Option<String>,
    /// `false`: the brain asks for confirmation only before quit/close shortcuts.
    pub confirmations: Option<bool>,
    /// `false`: per-app notes are never sent to the model in this session.
    pub app_notes: Option<bool>,
    /// Whether Guide/screen drawing (`draw` capability + lines) is enabled.
    pub draw_enabled: bool,
    /// Whether drawings appear in full-screen frames (`draw.visible`).
    pub draw_visible: bool,
    /// Whether `live` capability is advertised when supported by `AudioBackend`.
    pub live_enabled: bool,
    /// Whether `voice.out` capability is advertised when supported by `AudioBackend`.
    pub voice_out: bool,
    /// Whether `routines` capability is advertised.
    pub routines_enabled: bool,
    /// Pointer motion tolerance for user takeover detection.
    pub pointer_tolerance: PointerTolerance,
}

impl ClientConfig {
    pub fn new(client_name: &str) -> Self {
        ClientConfig {
            client_name: client_name.to_string(),
            mode: Mode::DryRun,
            scope: CaptureScope::FullScreen { display: 1 },
            drive_consent: false,
            confirm: ConfirmPolicy::Deny,
            platform: platform_of(client_name).map(str::to_string),
            owner_token: None,
            confirmations: None,
            app_notes: None,
            draw_enabled: true,
            draw_visible: true,
            live_enabled: true,
            voice_out: true,
            routines_enabled: false,
            pointer_tolerance: PointerTolerance::Standard,
        }
    }
}

/// `start` with an owner token, when the brain did not prove it holds it.
pub const NOT_OURS: &str = "brain not verified: the program at the brain's address did not prove it is the brain \
     this launch started, so nothing was sent. Another program may hold the port; close Voxis and start it again";

/// The brain's close reason when it serves only the app that started it
/// (in the brain's server/__init__.py).
const OWNER_ONLY_REASON: &str = "serves only the app that started it";

/// Said instead of a bare close when another Voxis's brain holds the port.
pub const ANOTHER_VOXIS: &str = "another Voxis is running, and its brain serves only the Voxis that started it, \
     so this run sent nothing. Close that Voxis first (on Windows, the \"Voxis brain\" window on the taskbar), \
     then start Voxis again";

fn closed(reason: Option<String>) -> String {
    match reason {
        Some(r) => format!("brain closed the session: {r}"),
        None => "brain closed the session".into(),
    }
}

/// A session refused because another Voxis started the brain gets the
/// plain words; any other error stays as it is.
fn another_voxis(error: String) -> String {
    if error.contains(OWNER_ONLY_REASON) {
        ANOTHER_VOXIS.into()
    } else {
        error
    }
}

/// Drains the user's input since the last call (the OS monitor).
pub type UserMonitor = Box<dyn FnMut() -> Vec<UserEvent>>;

/// Interactive confirmation prompt callback when `ConfirmPolicy::Prompt` is active
/// and no overlay handles the confirmation UI.
pub type ConfirmPrompter = Box<dyn FnMut(&ConfirmRequest) -> bool>;

fn terminal_confirm_prompt(req: &ConfirmRequest) -> bool {
    let stdin = std::io::stdin();
    if !stdin.is_terminal() {
        return false;
    }
    eprint!("Confirm action ({:.0}s): {} [y/N]: ", req.countdown_s, req.summary);
    let _ = std::io::stderr().flush();
    let mut line = String::new();
    match stdin.lock().read_line(&mut line) {
        Ok(0) | Err(_) => false,
        Ok(_) => {
            let a = line.trim().to_ascii_lowercase();
            a == "y" || a == "yes"
        }
    }
}

struct SeenCommands {
    capacity: usize,
    ids: HashSet<String>,
    order: VecDeque<String>,
}

impl SeenCommands {
    fn new(capacity: usize) -> Self {
        SeenCommands {
            capacity: capacity.max(1),
            ids: HashSet::new(),
            order: VecDeque::new(),
        }
    }

    fn take(&mut self, id: &str) -> bool {
        if !self.ids.insert(id.to_string()) {
            return false;
        }
        self.order.push_back(id.to_string());
        if self.order.len() > self.capacity
            && let Some(oldest) = self.order.pop_front()
        {
            self.ids.remove(&oldest);
        }
        true
    }

    fn reset(&mut self) {
        self.ids.clear();
        self.order.clear();
    }
}

/// Sanitize text for `answer.insert` (collapse whitespace to spaces, strip
/// Unicode control & format characters, cap at `MAX_TYPE_CHARS` scalars).
pub fn answer_for_insert(text: &str) -> Option<String> {
    let mut words = Vec::new();
    for raw in text.split_whitespace() {
        let cleaned: String = raw
            .chars()
            .filter(|&c| !c.is_control() && !is_unicode_format_char(c))
            .collect();
        if !cleaned.is_empty() {
            words.push(cleaned);
        }
    }
    if words.is_empty() {
        return None;
    }
    let joined: String = words.join(" ").chars().take(lines::MAX_TYPE_CHARS).collect();
    if joined.is_empty() { None } else { Some(joined) }
}

fn is_unicode_format_char(c: char) -> bool {
    matches!(
        c as u32,
        0x00AD
            | 0x061C
            | 0x180E
            | 0x200B..=0x200F
            | 0x202A..=0x202E
            | 0x2060..=0x206F
            | 0xFEFF
            | 0xFFF9..=0xFFFB
    )
}

fn decode_base64(input: &str) -> Result<Vec<u8>, ()> {
    fn val(b: u8) -> Result<u8, ()> {
        match b {
            b'A'..=b'Z' => Ok(b - b'A'),
            b'a'..=b'z' => Ok(b - b'a' + 26),
            b'0'..=b'9' => Ok(b - b'0' + 52),
            b'+' => Ok(62),
            b'/' => Ok(63),
            _ => Err(()),
        }
    }
    let bytes: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if bytes.is_empty() || bytes.len() % 4 != 0 {
        return Err(());
    }
    let mut out = Vec::with_capacity((bytes.len() / 4) * 3);
    for (idx, chunk) in bytes.chunks_exact(4).enumerate() {
        let last = idx + 1 == bytes.len() / 4;
        if chunk[0] == b'=' || chunk[1] == b'=' {
            return Err(());
        }
        let a = val(chunk[0])?;
        let b = val(chunk[1])?;
        if chunk[2] == b'=' {
            if !last || chunk[3] != b'=' {
                return Err(());
            }
            out.push((a << 2) | (b >> 4));
        } else if chunk[3] == b'=' {
            if !last {
                return Err(());
            }
            let c = val(chunk[2])?;
            out.push((a << 2) | (b >> 4));
            out.push((b << 4) | (c >> 2));
        } else {
            let c = val(chunk[2])?;
            let d = val(chunk[3])?;
            out.push((a << 2) | (b >> 4));
            out.push((b << 4) | (c >> 2));
            out.push((c << 6) | d);
        }
    }
    Ok(out)
}

/// Validate a target string for `open`. Returns `Ok(None)` for plain app names,
/// Windows drive/UNC paths, and folder aliases, or `Ok(Some(scheme))` for validated URLs.
pub fn validate_open_url(name: &str) -> Result<Option<String>, String> {
    validate_open_url_max(name, lines::MAX_OPEN_CHARS)
}

/// Same as [`validate_open_url`] with a configurable maximum character length.
pub fn validate_open_url_max(name: &str, max_chars: usize) -> Result<Option<String>, String> {
    let text = name.trim();
    if text.is_empty() || text.contains('\0') {
        return Err("bad_command: open target cannot be empty".into());
    }
    let bytes = text.as_bytes();
    // Single-letter Windows drive path like `C:\Users` or `C:/foo` is a folder, not a URL scheme.
    if bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && (bytes[2] == b'\\' || bytes[2] == b'/')
    {
        return Ok(None);
    }
    if text.starts_with("\\\\") {
        return Ok(None);
    }
    let Some(colon) = text.find(':') else {
        return Ok(None);
    };
    let prefix = &text[..colon];
    if prefix.is_empty()
        || !prefix.as_bytes()[0].is_ascii_alphabetic()
        || !prefix
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'.' | b'-'))
    {
        return Ok(None);
    }
    let scheme = prefix.to_ascii_lowercase();
    if !matches!(scheme.as_str(), "http" | "https" | "mailto") {
        return Err("open_scheme_refused: use an HTTP or HTTPS link or a mailto draft".into());
    }
    let invalid = || "open_invalid_url: check the address and encode spaces as %20".to_string();
    if text.chars().count() > max_chars
        || text.contains('\\')
        || text
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '"' | '\'' | '`' | '<' | '>'))
    {
        return Err(invalid());
    }
    // Verify percent-escapes are valid hex pairs and contain no decoded control or quote chars.
    let raw_bytes = text.as_bytes();
    let mut k = 0;
    while k < raw_bytes.len() {
        if raw_bytes[k] == b'%' {
            if k + 2 >= raw_bytes.len()
                || !raw_bytes[k + 1].is_ascii_hexdigit()
                || !raw_bytes[k + 2].is_ascii_hexdigit()
            {
                return Err(invalid());
            }
            let hex = std::str::from_utf8(&raw_bytes[k + 1..k + 3]).unwrap_or("00");
            if let Ok(byte) = u8::from_str_radix(hex, 16)
                && (byte < 0x20 || byte == 0x7f || matches!(byte, b'"' | b'\'' | b'`' | b'<' | b'>'))
            {
                return Err(invalid());
            }
            k += 3;
        } else {
            k += 1;
        }
    }
    let after = &text[colon + 1..];
    if scheme == "mailto" {
        if after.starts_with("//") || after.contains('#') {
            return Err(invalid());
        }
        let (addr, query) = after.split_once('?').unwrap_or((after, ""));
        let Some((user, domain)) = addr.split_once('@') else {
            return Err(invalid());
        };
        if user.is_empty()
            || user
                .chars()
                .any(|c| matches!(c, '@' | '/' | ':' | ',' | ';' | '?' | '&' | '%'))
            || domain.is_empty()
            || !domain
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        {
            return Err(invalid());
        }
        if !query.is_empty() {
            for field in query.split('&') {
                let Some((key, _val)) = field.split_once('=') else {
                    return Err(invalid());
                };
                let kl = key.to_ascii_lowercase();
                if kl != "subject" && kl != "body" {
                    return Err(invalid());
                }
            }
        }
    } else {
        let Some(rest) = after.strip_prefix("//") else {
            return Err(invalid());
        };
        let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
        if authority.is_empty() || authority.contains('@') || authority.contains('%') {
            return Err(invalid());
        }
        let (host, port_opt) = if let Some(rest_v6) = authority.strip_prefix('[') {
            let Some((v6, tail)) = rest_v6.split_once(']') else {
                return Err(invalid());
            };
            if v6.is_empty() {
                return Err(invalid());
            }
            if let Some(p) = tail.strip_prefix(':') {
                (v6, Some(p))
            } else if tail.is_empty() {
                (v6, None)
            } else {
                return Err(invalid());
            }
        } else if let Some((h, p)) = authority.split_once(':') {
            (h, Some(p))
        } else {
            (authority, None)
        };
        if host.is_empty() {
            return Err(invalid());
        }
        if let Some(port_s) = port_opt {
            if port_s.is_empty() {
                return Err(invalid());
            }
            let Ok(port) = port_s.parse::<u16>() else {
                return Err(invalid());
            };
            if port == 0 {
                return Err(invalid());
            }
        }
    }
    Ok(Some(scheme))
}

const KEEP_FRAMES: usize = 16;
const KEEP_TABLES: usize = 8;

const POINTER_REFUSAL_HINT: &str =
    "Background pointer input refused. Check that the requested point is inside the target window and unobstructed.";
const KEYBOARD_REFUSAL_HINT: &str = "Background keyboard/text input refused. Check that the target window is still open and the intended field is selected.";

struct InputRefusal {
    cmd_id: String,
    hint: &'static str,
}

/// Only attribute refusals when the plan identifies exactly one input family.
fn refusal_hint(events: &[plan::PlannedEvent]) -> Option<&'static str> {
    let (mut pointer, mut keys) = (false, false);
    for e in events {
        match e {
            plan::PlannedEvent::MouseMove { .. }
            | plan::PlannedEvent::MouseDown { .. }
            | plan::PlannedEvent::MouseUp { .. }
            | plan::PlannedEvent::Scroll { .. } => pointer = true,
            plan::PlannedEvent::KeyDown { .. }
            | plan::PlannedEvent::KeyUp { .. }
            | plan::PlannedEvent::Unicode { .. } => keys = true,
            plan::PlannedEvent::Sleep { .. } => {}
        }
    }
    match (pointer, keys) {
        (true, false) => Some(POINTER_REFUSAL_HINT),
        (false, true) => Some(KEYBOARD_REFUSAL_HINT),
        _ => None,
    }
}

/// Result of a single non-blocking or timed [`Client::pump_next`] step.
#[derive(Debug, Clone, PartialEq)]
pub enum PumpOutcome {
    Idle,
    Media,
    Event(BrainEvent),
}

pub struct Client<T: Transport> {
    pub cfg: ClientConfig,
    t: T,
    b: Backends,
    started: Instant,
    ids: u64,
    pub session: Option<String>,
    seq: u32,
    frames: VecDeque<(u32, Mapping)>,
    guard: FrameGuard,
    tables: VecDeque<(String, Vec<AxElement>)>,
    last_table: Option<(Vec<AxElement>, [u32; 2])>,
    table_serial: u32,
    arbiter: InputArbiter,
    /// Commands not finished yet, the running one first.
    queue: VecDeque<WireCommand>,
    /// When the `wait` at the front of the queue is over.
    wake: Option<Instant>,
    /// Results not sent yet.
    finished: Vec<CommandResult>,
    stopped: bool,
    /// Ring buffer of seen `cmd_id`s to deduplicate resent commands.
    seen_cmds: SeenCommands,
    /// Last command id finished in this session (`ax_focus.after_cmd`).
    last_ran_cmd: Option<String>,
    /// Coarsely rounded last `client.state` payload sent to avoid noisy traffic.
    last_state: Option<ClientState>,
    /// Active frame hold reason and start clock.
    frames_held: Option<(String, f64)>,
    /// Audio sequence counter and push-to-talk PCM fallback buffer.
    audio_seq: u32,
    talk_recording: bool,
    talk_pcm: Vec<u8>,
    /// The OS user-input monitor (low-level hooks on Windows), polled between
    /// brain messages and before every command, so takeover and Esc twice
    /// fire while a batch runs.
    monitor: Option<UserMonitor>,
    confirm_prompt: ConfirmPrompter,
    /// Local-only notes (never sent to the brain or a model).
    pub log: VecDeque<String>,
    pub said: VecDeque<String>,
    pub labels: VecDeque<String>,
    pub results: VecDeque<CommandResult>,
    pub live: Option<LiveState>,
    pub live_transcripts: VecDeque<LiveTranscript>,
    pub safety_events: VecDeque<(SafetyEvent, bool)>,
    pub clock_reports: VecDeque<ClockReport>,
    pub errors: VecDeque<ErrorEvent>,
    pub last_task: Option<TaskUpdated>,
    pub routines_supported: bool,
    /// Local Windows diagnostics, kept separate from the session log and wire results.
    refusals: VecDeque<InputRefusal>,
    results_total: u64,
    /// Pause desktop-input execution until the host UI acknowledges hiding/yielding.
    yield_gate: bool,
    awaiting_yield: Option<u64>,
    yield_seq: u64,
}

impl<T: Transport> Client<T> {
    pub fn new(cfg: ClientConfig, t: T, b: Backends) -> Self {
        let guard = FrameGuard::new(&cfg.scope);
        let tolerance = cfg.pointer_tolerance.effective(cfg.mode);
        Client {
            cfg,
            t,
            b,
            started: Instant::now(),
            ids: 0,
            session: None,
            seq: 0,
            frames: VecDeque::new(),
            guard,
            tables: VecDeque::new(),
            last_table: None,
            table_serial: 0,
            arbiter: InputArbiter::with_tolerance(tolerance),
            queue: VecDeque::new(),
            wake: None,
            finished: Vec::new(),
            stopped: false,
            seen_cmds: SeenCommands::new(SEEN_CMDS_CAPACITY),
            last_ran_cmd: None,
            last_state: None,
            frames_held: None,
            audio_seq: 0,
            talk_recording: false,
            talk_pcm: Vec::new(),
            monitor: None,
            confirm_prompt: Box::new(terminal_confirm_prompt),
            log: VecDeque::new(),
            said: VecDeque::new(),
            labels: VecDeque::new(),
            results: VecDeque::new(),
            live: None,
            live_transcripts: VecDeque::new(),
            safety_events: VecDeque::new(),
            clock_reports: VecDeque::new(),
            errors: VecDeque::new(),
            last_task: None,
            routines_supported: false,
            refusals: VecDeque::new(),
            results_total: 0,
            yield_gate: false,
            awaiting_yield: None,
            yield_seq: 0,
        }
    }

    pub fn now(&self) -> f64 {
        self.started.elapsed().as_secs_f64()
    }

    pub fn stopped(&self) -> bool {
        self.stopped
    }

    fn send(&mut self, kind: &str, data: &impl Serialize) -> Result<(), String> {
        self.ids += 1;
        let text = encode(kind, self.session.as_deref(), self.now(), self.ids, data);
        self.t.send_text(text)
    }

    fn binding(&self) -> Option<TargetBinding> {
        self.cfg.scope.binding()
    }

    pub fn draw_enabled(&self) -> bool {
        self.cfg.draw_enabled && self.b.overlay.supports_draw()
    }

    pub fn declared_capabilities(&self) -> Vec<String> {
        let is_private = matches!(self.cfg.scope, CaptureScope::Private { .. });
        let mut caps = Vec::new();
        if is_private {
            caps.push(CAPABILITIES[0].to_string());
            caps.push(CAPABILITIES[1].to_string());
        }
        for cap in self.b.audio.capabilities() {
            let allow = match cap.as_str() {
                "live" => self.cfg.live_enabled,
                "voice.out" => self.cfg.voice_out,
                _ => true,
            };
            if allow && !caps.contains(&cap) {
                caps.push(cap);
            }
        }
        if self.draw_enabled() {
            if !caps.contains(&"draw".to_string()) {
                caps.push("draw".into());
            }
            if self.cfg.draw_visible
                && self.b.overlay.draw_visible()
                && !is_private
                && !caps.contains(&"draw.visible".to_string())
            {
                caps.push("draw.visible".into());
            }
        }
        if self.cfg.routines_enabled && !caps.contains(&"routines".to_string()) {
            caps.push("routines".into());
        }
        caps
    }

    /// Send `session.create` and wait for `session.created`.
    pub fn start(&mut self, timeout: Duration) -> Result<SessionCreated, String> {
        let mut modes = vec![Mode::DryRun];
        if self.cfg.mode != Mode::DryRun {
            modes.push(self.cfg.mode);
        }
        let target_app = match &self.cfg.scope {
            CaptureScope::Private { name, .. } => Some(name.clone()),
            CaptureScope::FullScreen { .. } => None,
        };
        let capture = match &self.cfg.scope {
            CaptureScope::Private { .. } => Some("app".to_string()),
            CaptureScope::FullScreen { .. } => Some("screen".to_string()),
        };
        let capabilities = self.declared_capabilities();
        // The brain uses the first display until the frame metadata arrives.
        let mut displays = self.b.capture.displays();
        if self.cfg.platform.as_deref() == Some("windows")
            && let CaptureScope::Private { display, .. } = self.cfg.scope
            && let Some(index) = displays.iter().position(|d| d.id == display)
        {
            displays[..=index].rotate_right(1);
        }
        let mut create = SessionCreate {
            client: self.cfg.client_name.clone(),
            displays,
            modes,
            mode: self.cfg.mode,
            input_backend: if self.cfg.mode.posts_nothing() {
                "dry-run".into()
            } else {
                self.b.input.name().into()
            },
            target_app,
            capabilities,
            drive_consent: (self.cfg.mode == Mode::Drive).then_some(self.cfg.drive_consent),
            capture,
            confirmations: self.cfg.confirmations,
            platform: self.cfg.platform.clone(),
            app_notes: self.cfg.app_notes,
            owner_nonce: None,
            owner_proof: None,
        };
        let mut expected = None;
        if let Some(token) = &self.cfg.owner_token {
            let nonce = owner::random_hex()?;
            create.owner_proof = Some(owner::proof(token, owner::Role::App, &nonce));
            expected = Some(owner::proof(token, owner::Role::Brain, &nonce));
            create.owner_nonce = Some(nonce);
        }
        self.send(ev::SESSION_CREATE, &create)?;
        let deadline = Instant::now() + timeout;
        let Some(expected) = expected else {
            while Instant::now() < deadline {
                let event = self.pump(deadline - Instant::now()).map_err(another_voxis)?;
                if let Some(BrainEvent::SessionCreated(c)) = event {
                    return Ok(c);
                }
            }
            return Err("no session.created from the brain".into());
        };
        // Until the brain proves the token, nothing it sends is acted on:
        // only session.created is read and every other event is dropped (no
        // command runs, no element table or confirmation reply goes out), as
        // in the Mac app. A brain started with a token closes a session that
        // does not prove it; one that does not answer is no more ours.
        while Instant::now() < deadline {
            let text = match self.t.recv(deadline - Instant::now()) {
                Ok(None) | Ok(Some(Incoming::Binary(_))) => continue,
                Ok(Some(Incoming::Text(t))) => t,
                Ok(Some(Incoming::Closed)) => {
                    let why = closed(self.t.close_reason());
                    return Err(another_voxis(format!("{NOT_OURS} ({why})")));
                }
                Err(e) => return Err(format!("{NOT_OURS} ({e})")),
            };
            let Ok(BrainEvent::SessionCreated(c)) = BrainEvent::parse(&text) else {
                continue;
            };
            if !c.owner_proof.as_deref().is_some_and(|p| owner::matches(p, &expected)) {
                return Err(NOT_OURS.into());
            }
            self.handle(&BrainEvent::SessionCreated(c.clone()))?;
            return Ok(c);
        }
        Err(format!("{NOT_OURS} (no session.created from the brain)"))
    }

    pub fn send_text(&mut self, text: &str) -> Result<(), String> {
        self.send_text_options(text, false, false, false)
    }

    pub fn send_text_options(
        &mut self,
        text: &str,
        replay: bool,
        routine_only: bool,
        spoken: bool,
    ) -> Result<(), String> {
        let payload = InputTextAppend {
            text: text.to_string(),
            replay: replay.then_some(true),
            routine_only: routine_only.then_some(true),
            spoken: spoken.then_some(true),
        };
        self.send(ev::INPUT_TEXT_APPEND, &payload)
    }

    pub fn start_live(&mut self, provider: Option<&str>, speak: bool) -> Result<(), String> {
        self.stopped = false;
        self.arbiter.kill.reset();
        if let Err(err) = self.b.audio.start_mic() {
            push_bounded(&mut self.log, format!("mic start skipped: {err}"), MAX_LOG_ENTRIES);
        }
        self.send(
            ev::LIVE_START,
            &LiveStart {
                provider: provider.map(str::to_string),
                speak: Some(speak),
            },
        )
    }

    pub fn stop_live(&mut self) -> Result<(), String> {
        self.b.audio.stop_mic();
        self.b.audio.flush_voice();
        self.send(ev::LIVE_STOP, &Empty {})
    }

    /// Stop the running brain task and Live session (UI Stop button / hotkey).
    /// Sends `computer.input.nack` with `NackScope::Escape` so the brain cancels
    /// `self.job`, closes `self.current`, and stops Live without permanently
    /// locking this client (`self.stopped` stays false so the next request runs).
    pub fn stop_task(&mut self) -> Result<(), String> {
        self.b.audio.stop_mic();
        self.b.audio.flush_voice();
        let released = self.release_input();
        self.wake = None;
        self.awaiting_yield = None;
        let cmd_ids: Vec<String> = self.queue.drain(..).map(|c| c.cmd_id).collect();
        let at = self.now();
        self.finished.extend(cmd_ids.iter().map(|id| CommandResult {
            cmd_id: id.clone(),
            ok: false,
            at,
            error: Some("bad_command: stopped by the user".into()),
            observed: None,
        }));
        let nack = InputNack {
            scope: NackScope::Escape,
            cmd_ids,
            released,
        };
        self.send(ev::INPUT_NACK, &nack)?;
        self.send_results()
    }

    pub fn begin_talk(&mut self) -> Result<(), String> {
        self.stopped = false;
        self.arbiter.kill.reset();
        self.talk_pcm.clear();
        self.talk_recording = true;
        self.b.audio.start_mic()
    }

    pub fn send_audio_chunk(&mut self, pcm: &[u8]) -> Result<(), String> {
        if pcm.len() % 2 != 0 {
            return Err("PCM16 audio chunk must have an even byte length".into());
        }
        if pcm.is_empty() {
            return Ok(());
        }
        if self.talk_recording && self.talk_pcm.len() + pcm.len() <= MAX_FALLBACK_AUDIO_BYTES {
            self.talk_pcm.extend_from_slice(pcm);
        }
        self.audio_seq = self.audio_seq.wrapping_add(1);
        self.t
            .send_binary(media::encode(MediaKind::AudioIn, self.now(), self.audio_seq, pcm))
    }

    pub fn end_audio(&mut self) -> Result<(), String> {
        let tail = self.b.audio.drain_mic_pcm();
        if !tail.is_empty() {
            self.send_audio_chunk(&tail)?;
        }
        self.talk_recording = false;
        self.b.audio.stop_mic();
        self.send(ev::INPUT_AUDIO_END, &Empty {})
    }

    pub fn poll_audio(&mut self) -> Result<(), String> {
        let pcm = self.b.audio.drain_mic_pcm();
        if !pcm.is_empty() && (self.talk_recording || self.live.as_ref().is_some_and(|l| l.on)) {
            self.send_audio_chunk(&pcm)?;
        }
        Ok(())
    }

    pub fn set_memory(&mut self, text: &str) -> Result<(), String> {
        let clipped: String = text.chars().take(MAX_MEMORY_CHARS).collect();
        self.send(ev::MEMORY_SET, &MemorySet { text: clipped })
    }

    pub fn set_routines(&mut self, routines: Vec<Routine>) -> Result<(), String> {
        if !self.routines_supported {
            push_bounded(
                &mut self.log,
                "routines.set sent while brain did not advertise routines support".into(),
                MAX_LOG_ENTRIES,
            );
        }
        self.send(ev::ROUTINES_SET, &RoutinesSet { routines })
    }

    pub fn insert_answer(&mut self, text: &str) -> Result<bool, String> {
        let Some(clean) = answer_for_insert(text) else {
            return Ok(false);
        };
        self.stopped = false;
        self.arbiter.kill.reset();
        self.send(ev::ANSWER_INSERT, &AnswerInsert { text: clean })?;
        Ok(true)
    }

    pub fn send_draw_event(&mut self, event: DrawEvent) -> Result<(), String> {
        if !self.draw_enabled() {
            return Ok(());
        }
        self.send(ev::DRAW_EVENT, &event)
    }

    pub fn task_activate(&mut self, task_id: TaskId) -> Result<(), String> {
        self.send(ev::TASK_ACTIVATE, &TaskAction { task_id })
    }

    pub fn task_dismiss(&mut self, task_id: TaskId) -> Result<(), String> {
        self.send(ev::TASK_DISMISS, &TaskAction { task_id })
    }

    pub fn task_finish(&mut self, task_id: TaskId) -> Result<(), String> {
        self.send(ev::TASK_FINISH, &TaskAction { task_id })
    }

    /// Monotonic count of all command results emitted in this session
    /// (unaffected by `results` buffer eviction).
    pub fn total_results(&self) -> u64 {
        self.results_total
    }

    /// Drain consumed UI/event buffers for long-running GUI sessions and return
    /// any queued local log lines in FIFO order.
    pub fn drain_consumed_events(&mut self) -> Vec<String> {
        self.said.clear();
        self.labels.clear();
        self.live_transcripts.clear();
        self.safety_events.clear();
        self.clock_reports.clear();
        self.errors.clear();
        self.refusals.clear();
        self.log.drain(..).collect()
    }

    /// Require explicit UI yield acknowledgement before executing desktop input in Drive/Live.
    pub fn set_yield_gate(&mut self, enabled: bool) {
        self.yield_gate = enabled;
        if !enabled {
            self.awaiting_yield = None;
        }
    }

    pub fn pending_yield_seq(&self) -> Option<u64> {
        self.awaiting_yield
    }

    /// Notify the session that the host UI has finished yielding focus/windows
    /// for `seq`, allowing queued desktop input to run.
    pub fn acknowledge_yield(&mut self, seq: u64) -> Result<(), String> {
        if self.awaiting_yield == Some(seq) {
            self.awaiting_yield = None;
            return self.run_queue();
        }
        Ok(())
    }

    fn command_needs_yield(&self, line: &str) -> bool {
        lines::parse_with_draw(line, self.draw_enabled()).is_ok_and(|l| l.posts_input())
    }

    pub fn set_confirm_prompter(&mut self, prompter: ConfirmPrompter) {
        self.confirm_prompt = prompter;
    }

    pub fn set_frames_held(&mut self, reason: Option<String>) {
        match reason {
            Some(why) => {
                if self.frames_held.is_none() {
                    self.frames_held = Some((why, self.now()));
                }
            }
            None => {
                self.frames_held = None;
            }
        }
        self.last_state = None;
    }

    /// Capture and send one frame if the scope allows it, then the target's
    /// element table (Private mode). Returns whether a frame was sent.
    pub fn capture_once(&mut self) -> Result<bool, String> {
        if self.stopped || self.guard.tripped().is_some() {
            return Ok(false);
        }
        // Live layout first (#748): bounds, windows and input must agree
        // with the OS right now, not with startup coordinates.
        self.b.capture.refresh();
        let display = self.cfg.scope.display();
        let bounds = self.b.capture.display_bounds(display).ok_or("unknown display")?;
        let windows = self.b.capture.windows();
        let plan = match privacy::plan_capture(&self.cfg.scope, bounds, &windows) {
            Ok(p) => p,
            Err(why) => {
                push_bounded(&mut self.log, format!("no frame: {why:?}"), MAX_LOG_ENTRIES);
                return Ok(false);
            }
        };
        // Commands run in this same loop, so every input acknowledged so far
        // was posted before this instant and none during the grab.
        let captured = self.now();
        let frame = self.b.capture.grab(display, &plan)?;
        if !self.guard.allow(frame.owner, self.b.probe.as_ref()) {
            push_bounded(
                &mut self.log,
                format!("capture stopped: {}", self.guard.tripped().unwrap_or("guard")),
                MAX_LOG_ENTRIES,
            );
            return Ok(false);
        }
        if self.frames_held.is_some() {
            self.frames_held = None;
            self.last_state = None;
        }
        self.seq += 1;
        let seq = self.seq;
        let size = [frame.width, frame.height];
        self.t
            .send_binary(media::encode(MediaKind::ScreenFrame, self.now(), seq, &frame.jpeg))?;
        let private = plan.keep.is_some();
        let meta = FrameMeta {
            seq,
            width: frame.width,
            height: frame.height,
            display,
            scale: frame.width as f64 / plan.region[2],
            changed_rect: None,
            region: private.then_some(plan.region),
            windows: plan.windows,
            captured: Some(captured),
        };
        self.send(ev::FRAME_META, &meta)?;
        let mapping = Mapping {
            region: plan.region,
            frame: size,
        };
        self.frames.push_back((seq, mapping));
        self.b.overlay.on_frame_mapping(&mapping);
        while self.frames.len() > KEEP_FRAMES {
            self.frames.pop_front();
        }
        if let Some(target) = self.binding() {
            self.send_table(target, seq, plan.region, size)?;
        }
        Ok(true)
    }

    fn send_table(&mut self, target: TargetBinding, seq: u32, region: [f64; 4], size: [u32; 2]) -> Result<(), String> {
        let tree = self.b.ax.tree(target, region, size)?;
        let (elements, truncated) = privacy::element_table(&tree, target, size);
        if self.last_table.as_ref() == Some(&(elements.clone(), size))
            && let Some((table, _)) = self.tables.back()
        {
            let table = table.clone();
            return self.send(
                ev::AX_ELEMENTS,
                &AxElements {
                    table,
                    frame_seq: seq,
                    frame: size,
                    elements: None,
                    truncated: None,
                    unchanged: Some(true),
                },
            );
        }
        self.table_serial += 1;
        let table = format!("t{}", self.table_serial);
        self.tables.push_back((table.clone(), elements.clone()));
        while self.tables.len() > KEEP_TABLES {
            self.tables.pop_front();
        }
        self.last_table = Some((elements.clone(), size));
        self.send(
            ev::AX_ELEMENTS,
            &AxElements {
                table,
                frame_seq: seq,
                frame: size,
                elements: Some(elements),
                truncated: truncated.then_some(true),
                unchanged: None,
            },
        )
    }

    /// Poll overlay replies/draw events and mic audio, receive and handle at
    /// most one message, and carry on after a `wait` that is over. Returns early
    /// when a `wait` ends before `timeout`.
    pub fn pump(&mut self, timeout: Duration) -> Result<Option<BrainEvent>, String> {
        match self.pump_next(timeout)? {
            PumpOutcome::Event(ev) => Ok(Some(ev)),
            PumpOutcome::Media | PumpOutcome::Idle => Ok(None),
        }
    }

    /// Like [`Self::pump`], but distinguishes incoming binary media frames from an
    /// empty socket so event loops can drain queued audio + events without stalling.
    pub fn pump_next(&mut self, timeout: Duration) -> Result<PumpOutcome, String> {
        self.poll_overlay()?;
        let left = |t: Instant| t.saturating_duration_since(Instant::now());
        let timeout = self.wake.map_or(timeout, |t| timeout.min(left(t)));
        let text = match self.t.recv(timeout)? {
            // Only when nothing has arrived: a stop already sent comes first.
            None => {
                if self.awaiting_yield.is_some() {
                    return Ok(PumpOutcome::Idle);
                }
                return self.run_queue().map(|_| PumpOutcome::Idle);
            }
            Some(Incoming::Binary(bytes)) => {
                if !self.stopped
                    && let Ok((MediaKind::VoiceOut, _ts, _seq, payload)) = media::decode(&bytes)
                {
                    self.b.audio.play_voice_pcm(payload);
                }
                return Ok(PumpOutcome::Media);
            }
            Some(Incoming::Closed) => return Err(closed(self.t.close_reason())),
            Some(Incoming::Text(t)) => t,
        };
        let event = BrainEvent::parse(&text)?;
        self.handle(&event)?;
        self.poll_overlay()?;
        Ok(PumpOutcome::Event(event))
    }

    pub fn poll_overlay(&mut self) -> Result<(), String> {
        let replies = self.b.overlay.poll_confirm_replies();
        for reply in replies {
            self.send(ev::CONFIRM_REPLY, &reply)?;
        }
        let draw_events = self.b.overlay.poll_draw_events();
        if self.draw_enabled() {
            for ev in draw_events {
                self.send(ev::DRAW_EVENT, &ev)?;
            }
        }
        Ok(())
    }

    fn handle(&mut self, event: &BrainEvent) -> Result<(), String> {
        match event {
            BrainEvent::SessionCreated(c) => {
                self.session = Some(c.session.clone());
                self.routines_supported = c.routines == Some(true);
                self.seen_cmds.reset();
            }
            BrainEvent::Label(l) => {
                if matches!(l.label.as_str(), "Paused" | "Listening") {
                    // The task ended. As on macOS, what is left never runs and
                    // nothing stays held; the brain forgets its holds here too.
                    self.queue.clear();
                    self.wake = None;
                    self.awaiting_yield = None;
                    self.release_input();
                }
                push_bounded(&mut self.labels, l.label.clone(), MAX_EVENT_HISTORY);
                self.b.overlay.on_label(l);
            }
            BrainEvent::Say(s) => {
                push_bounded(&mut self.said, s.text.clone(), MAX_EVENT_HISTORY);
                self.b.overlay.on_say(&s.text);
                if self.live.as_ref().is_none_or(|l| !l.on) && !self.stopped {
                    self.b.audio.speak_text(&s.text);
                }
            }
            BrainEvent::SafetyStarted(s) => {
                push_safety_bounded(&mut self.safety_events, (s.clone(), false), MAX_SAFETY_EVENTS);
                self.b.overlay.on_safety_started(s);
            }
            BrainEvent::SafetyFinished(s) => {
                push_safety_bounded(&mut self.safety_events, (s.clone(), true), MAX_SAFETY_EVENTS);
                self.b.overlay.on_safety_finished(s);
            }
            BrainEvent::InkDraw(ink) => {
                self.b.overlay.on_ink_draw(ink);
            }
            BrainEvent::ClockReport(report) => {
                push_bounded(&mut self.clock_reports, report.clone(), MAX_EVENT_HISTORY);
                self.b.overlay.on_clock_report(report);
            }
            BrainEvent::LiveState(l) => {
                self.live = if l.on { Some(l.clone()) } else { None };
                if !l.on {
                    self.b.audio.flush_voice();
                    self.b.audio.stop_mic();
                }
                self.b.overlay.on_live_state(l);
            }
            BrainEvent::LiveTranscript(t) => {
                push_bounded(&mut self.live_transcripts, t.clone(), MAX_EVENT_HISTORY);
                self.b.overlay.on_live_transcript(t);
            }
            BrainEvent::LiveActivity(a) => {
                if a.interrupted == Some(true) {
                    self.b.audio.flush_voice();
                }
                self.b.overlay.on_live_activity(a);
            }
            BrainEvent::Error(e) => {
                push_bounded(
                    &mut self.log,
                    format!("brain error {}: {}", e.code, e.message),
                    MAX_LOG_ENTRIES,
                );
                push_bounded(&mut self.errors, e.clone(), MAX_EVENT_HISTORY);
                if e.code == "audio" && e.speech_fallback == Some(true) && !self.talk_pcm.is_empty() {
                    let pcm = std::mem::take(&mut self.talk_pcm);
                    if let Some(text) = self.b.audio.transcribe_fallback(&pcm) {
                        let clean = text.trim().to_string();
                        if !clean.is_empty() {
                            self.stopped = false;
                            self.arbiter.kill.reset();
                            self.send_text_options(&clean, false, false, true)?;
                        }
                    }
                }
            }
            BrainEvent::Commands(c) => {
                let mut added_desktop_action = false;
                for cmd in &c.cmds {
                    if self.seen_cmds.take(&cmd.cmd_id) {
                        if self.command_needs_yield(&cmd.line) {
                            added_desktop_action = true;
                        }
                        self.queue.push_back(cmd.clone());
                    } else {
                        push_bounded(
                            &mut self.log,
                            format!("cmd {}: delivered again, not run", cmd.cmd_id),
                            MAX_LOG_ENTRIES,
                        );
                    }
                }
                let gate_active = self.yield_gate
                    && !self.cfg.mode.posts_nothing()
                    && (self.cfg.mode == Mode::Drive || self.live.as_ref().is_some_and(|l| l.on));
                if gate_active && added_desktop_action {
                    self.yield_seq = self.yield_seq.wrapping_add(1).max(1);
                    self.awaiting_yield = Some(self.yield_seq);
                } else if self.awaiting_yield.is_none() {
                    self.run_queue()?;
                }
            }
            BrainEvent::ConfirmRequest(r) => {
                let approved = match confirm_policy_decision(self.cfg.confirm, self.stopped) {
                    Some(v) => v,
                    None => {
                        if self.b.overlay.request_confirm(r) {
                            return Ok(());
                        }
                        (self.confirm_prompt)(r)
                    }
                };
                push_bounded(
                    &mut self.log,
                    format!("confirm {:?}: {}", approved, r.summary),
                    MAX_LOG_ENTRIES,
                );
                self.send(
                    ev::CONFIRM_REPLY,
                    &ConfirmReply {
                        confirm_id: r.confirm_id.clone(),
                        approved,
                    },
                )?;
            }
            BrainEvent::AxQuery(q) => {
                // Only the bound target's elements; without one, nothing (no other app is read).
                let (elements, windows, frame) = match (self.binding(), self.frames.back().map(|(_, m)| *m)) {
                    (Some(target), Some(m)) => {
                        let tree = self.b.ax.tree(target, m.region, m.frame)?;
                        let els = privacy::element_table(&tree, target, m.frame).0;
                        let sx = m.frame[0] as f64 / m.region[2];
                        let sy = m.frame[1] as f64 / m.region[3];
                        let wins: Vec<[i64; 4]> = self
                            .b
                            .capture
                            .windows()
                            .into_iter()
                            .filter(|w| w.owner == target && w.on_screen && w.rect[2] > 0.0 && w.rect[3] > 0.0)
                            .map(|w| {
                                [
                                    ((w.rect[0] - m.region[0]) * sx).round() as i64,
                                    ((w.rect[1] - m.region[1]) * sy).round() as i64,
                                    (w.rect[2] * sx).round() as i64,
                                    (w.rect[3] * sy).round() as i64,
                                ]
                            })
                            .collect();
                        (els, (!wins.is_empty()).then_some(wins), Some(m.frame))
                    }
                    _ => (Vec::new(), None, None),
                };
                let app = match &self.cfg.scope {
                    CaptureScope::Private { name, .. } => Some(name.clone()),
                    CaptureScope::FullScreen { .. } => None,
                };
                self.send(
                    ev::AX_RESULT,
                    &AxResult {
                        query_id: q.query_id.clone(),
                        app,
                        elements,
                        windows,
                        frame,
                    },
                )?;
            }
            BrainEvent::TaskUpdated(t) => {
                self.last_task = Some(t.clone());
                self.b.overlay.on_task_updated(t);
            }
        }
        Ok(())
    }

    /// Run queued commands up to a `wait` that is not over, and send their
    /// results. It never sleeps: frames, queries and stop go on meanwhile.
    fn run_queue(&mut self) -> Result<(), String> {
        if self.awaiting_yield.is_some() {
            return Ok(());
        }
        while let Some(c) = self.queue.front().cloned() {
            // The user moves first: a takeover or Esc twice since the last
            // command NACKs the rest, which then never run.
            if self.poll_user()? != Decision::Ignore {
                break;
            }
            if let Ok(Line::Wait { ms }) = lines::parse(&c.line)
                && !self.stopped
            {
                let now = Instant::now();
                if now < *self.wake.get_or_insert(now + Duration::from_millis(ms)) {
                    break;
                }
                self.wake = None;
            }
            let result = self.execute(&c);
            self.finished.push(result);
            self.queue.pop_front();
        }
        self.send_results()
    }

    fn send_results(&mut self) -> Result<(), String> {
        if self.finished.is_empty() {
            return Ok(());
        }
        let results = std::mem::take(&mut self.finished);
        self.results_total = self.results_total.saturating_add(results.len() as u64);
        for res in &results {
            push_bounded(&mut self.results, res.clone(), MAX_EVENT_HISTORY);
        }
        self.send(ev::COMMAND_RESULTS, &CommandResults { results })
    }

    fn execute(&mut self, c: &WireCommand) -> CommandResult {
        let outcome = self.run(c);
        self.last_ran_cmd = Some(c.cmd_id.clone());
        let at = self.now();
        match outcome {
            Ok(observed) => CommandResult {
                cmd_id: c.cmd_id.clone(),
                ok: true,
                at,
                error: None,
                observed: Some(observed),
            },
            Err(error) => CommandResult {
                cmd_id: c.cmd_id.clone(),
                ok: false,
                at,
                error: Some(error),
                observed: None,
            },
        }
    }

    fn run(&mut self, c: &WireCommand) -> Result<Value, String> {
        if self.stopped {
            return Err("bad_command: stopped by the user".into());
        }
        let draw_on = self.draw_enabled();
        let line = lines::parse_with_draw(&c.line, draw_on).map_err(|e| format!("bad_command: {e}"))?;
        if let Line::Draw(draw_cmd) = line {
            return self.run_draw(c, draw_cmd);
        }
        if !line.posts_input() {
            return Ok(json!({ "via": "noop" }));
        }
        let target = self.binding();
        safety::check_mode(self.cfg.mode, c.mode, self.cfg.drive_consent, target.is_some())?;
        if line.is_element() {
            return self.run_element(c, &line);
        }
        if matches!(&line, Line::Release { key } if key == "all") {
            if self.cfg.mode == Mode::DryRun {
                return Ok(json!({ "via": "dry-run", "planned": ["release all"] }));
            }
            // The brain's own `release all` ends a drag where the pointer is.
            let released = self.release(false);
            return Ok(json!({ "via": "hid-events", "released": released }));
        }
        if let Line::Copy { .. } = &line {
            return self.copy_image(c);
        }
        if let Line::Open { target } = &line {
            return self.open(target);
        }
        let seq = c.frame_seq.or(c.seq).ok_or("no_frame_mapping")?;
        let mapping = self
            .frames
            .iter()
            .find(|(s, _)| *s == seq)
            .map(|(_, m)| *m)
            .ok_or("no_frame_mapping")?;
        let events = plan::plan(&line, &mapping)?;
        if self.cfg.mode == Mode::DryRun {
            let planned: Vec<String> = events.iter().map(ToString::to_string).collect();
            return Ok(json!({ "via": "dry-run", "planned": planned }));
        }
        if let Some(PlannedEvent::MouseMove { x, y }) =
            events.iter().find(|e| matches!(e, PlannedEvent::MouseMove { .. }))
        {
            self.b.overlay.on_target_action(*x, *y);
        }
        match self.b.input.post(&events, self.cfg.mode, target) {
            Ok(via) => Ok(json!({ "via": via })),
            Err(e) => {
                // Part of the events may have gone out: let go of anything
                // the agent still holds before reporting the failure.
                let released = self.release_input();
                if !released.is_empty() {
                    push_bounded(
                        &mut self.log,
                        format!("released after a failed post: {released:?}"),
                        MAX_LOG_ENTRIES,
                    );
                }
                if self.cfg.platform.as_deref() == Some("windows")
                    && self.cfg.mode == Mode::Background
                    && e == "off_target_window"
                    && let Some(hint) = refusal_hint(&events)
                {
                    push_bounded(
                        &mut self.refusals,
                        InputRefusal {
                            cmd_id: c.cmd_id.clone(),
                            hint,
                        },
                        MAX_EVENT_HISTORY,
                    );
                }
                Err(e)
            }
        }
    }

    /// Let go of every key and button the agent holds (drive mode), as a stop
    /// does: a held mouse button goes back to where it went down first.
    /// Returns the names released; a failure is logged, never fatal.
    pub fn release_input(&mut self) -> Vec<String> {
        self.release(true)
    }

    fn release(&mut self, back: bool) -> Vec<String> {
        if self.cfg.mode.posts_nothing() {
            return Vec::new();
        }
        let res = if back {
            self.b.input.let_go()
        } else {
            self.b.input.release_all()
        };
        match res {
            Ok(names) => names,
            Err(e) => {
                push_bounded(&mut self.log, format!("release failed: {e}"), MAX_LOG_ENTRIES);
                Vec::new()
            }
        }
    }

    /// Update the active display for FullScreen sessions (e.g. cursor monitor before task start).
    pub fn sync_fullscreen_cursor_display(&mut self, x: f64, y: f64) {
        if let CaptureScope::FullScreen { display } = self.cfg.scope {
            let displays = self.b.capture.displays();
            let next = privacy::resolve_display(None, None, Some((x, y)), &displays, &[]);
            if next != display {
                self.cfg.scope = CaptureScope::FullScreen { display: next };
            }
        }
    }

    /// The OS user-input monitor, polled between brain messages and before
    /// every command.
    pub fn set_user_monitor(&mut self, monitor: UserMonitor) {
        self.monitor = Some(monitor);
    }

    /// Feed everything the user did since the last poll to the session.
    /// Returns the strongest decision (KillAll over Interrupt over Ignore).
    pub fn poll_user(&mut self) -> Result<Decision, String> {
        let events = match self.monitor.as_mut() {
            Some(m) => m(),
            None => return Ok(Decision::Ignore),
        };
        let mut strongest = Decision::Ignore;
        for e in events {
            match self.on_user_event(e)? {
                Decision::KillAll => strongest = Decision::KillAll,
                Decision::Interrupt if strongest == Decision::Ignore => strongest = Decision::Interrupt,
                _ => {}
            }
        }
        Ok(strongest)
    }

    /// `open "name"`: no input events. Validated URL schemes (`http`, `https`,
    /// `mailto`), folders, and apps. A session with a target app opens only
    /// that app (or a web link through that target browser). Dry-run plans it;
    /// acting modes delegate to `ShellBackend::open_target`.
    fn open(&mut self, name: &str) -> Result<Value, String> {
        let app = |s: &str| s.trim().to_lowercase().trim_end_matches(".exe").to_string();
        let scheme = validate_open_url(name)?;
        if let CaptureScope::Private { name: target, .. } = &self.cfg.scope {
            match scheme.as_deref() {
                Some("mailto") => return Err("off_target_app".into()),
                Some("http") | Some("https") => {}
                _ => {
                    if app(name) != app(target) {
                        return Err("off_target_app".into());
                    }
                }
            }
        }
        if self.cfg.mode == Mode::DryRun {
            return Ok(json!({ "via": "dry-run", "planned": ["open"] }));
        }
        let bound_app = match &self.cfg.scope {
            CaptureScope::Private { name, .. } => Some(name.as_str()),
            CaptureScope::FullScreen { .. } => None,
        };
        self.b.overlay.on_open_target(name);
        let via = self.b.shell.open_target(name, self.cfg.mode, bound_app)?;
        Ok(json!({ "via": via }))
    }

    /// `copy X Y W H`: decode the PNG region cut by the brain and write it to
    /// the clipboard via `ShellBackend::copy_image`.
    fn copy_image(&mut self, c: &WireCommand) -> Result<Value, String> {
        let png_b64 = c
            .image
            .as_ref()
            .map(|img| img.png.as_str())
            .ok_or("bad_command: copy came without a picture")?;
        let png = decode_base64(png_b64).map_err(|_| "bad_command: copy came without a picture".to_string())?;
        if png.is_empty() || png.len() > MAX_CLIPBOARD_PNG_BYTES || !png.starts_with(&[0x89, 0x50, 0x4E, 0x47]) {
            return Err("bad_command: copy came without a picture".into());
        }
        if self.cfg.mode == Mode::DryRun {
            return Ok(json!({ "via": "dry-run", "copied": "picture", "planned": ["copy"] }));
        }
        let via = self.b.shell.copy_image(&png, self.cfg.mode)?;
        Ok(json!({ "via": via, "copied": "picture" }))
    }

    /// Draw lines (`x-draw`): valid in every mode including Guide, never posts input.
    fn run_draw(&mut self, c: &WireCommand, cmd: DrawCommand) -> Result<Value, String> {
        if let Some(m) = c.mode
            && m != self.cfg.mode
        {
            return Err(format!(
                "bad_command: mode {} in a {} session",
                m.as_str(),
                self.cfg.mode.as_str()
            ));
        }
        if let Some(n) = cmd.element {
            let (current, mapping) = self.resolve_element(c, n)?;
            self.b.overlay.on_draw_line(&cmd, Some(&current), Some(&mapping))?;
            return Ok(json!({ "via": "overlay" }));
        }
        let seq = c.frame_seq.or(c.seq);
        let mapping = match seq {
            Some(s) => self.frames.iter().find(|(fs, _)| *fs == s).map(|(_, m)| *m),
            None => self.frames.back().map(|(_, m)| *m),
        };
        if seq.is_some()
            && mapping.is_none()
            && !matches!(cmd.shape, DrawShape::Clear | DrawShape::Erase)
            && !cmd.nums.is_empty()
        {
            return Err("no_frame_mapping".into());
        }
        self.b.overlay.on_draw_line(&cmd, None, mapping.as_ref())?;
        Ok(json!({ "via": "overlay" }))
    }

    fn resolve_element(&mut self, c: &WireCommand, n: u32) -> Result<(AxElement, Mapping), String> {
        let target = self.binding().ok_or("no_target_app")?;
        let r = c.element.as_ref().ok_or("bad_command: element line without a table")?;
        if n != r.n {
            return Err("bad_command: element id differs from the table reference".into());
        }
        let (_, table) = self.tables.iter().find(|(t, _)| *t == r.table).ok_or("stale_target")?;
        let el = table.iter().find(|e| e.n == Some(n)).cloned().ok_or("stale_target")?;
        let m = self.frames.back().map(|(_, m)| *m).ok_or("no_frame_mapping")?;
        let tree = self.b.ax.tree(target, m.region, m.frame)?;
        let (now, _) = privacy::element_table(&tree, target, m.frame);
        let same_meta = |e: &AxElement| {
            e.role == el.role
                && (
                    e.title.as_ref(),
                    e.label.as_ref(),
                    e.placeholder.as_ref(),
                    e.id.as_ref(),
                ) == (
                    el.title.as_ref(),
                    el.label.as_ref(),
                    el.placeholder.as_ref(),
                    el.id.as_ref(),
                )
        };
        let within = |e: &AxElement, tol: i64| {
            same_meta(e)
                && (e.x - el.x).abs() <= tol
                && (e.y - el.y).abs() <= tol
                && (e.w - el.w).abs() <= tol
                && (e.h - el.h).abs() <= tol
        };
        let has_identity = el.title.is_some() || el.label.is_some() || el.placeholder.is_some() || el.id.is_some();
        let current = now
            .iter()
            .find(|e| within(e, 1))
            .or_else(|| {
                has_identity
                    .then(|| {
                        now.iter().filter(|e| within(e, 8)).min_by_key(|e| {
                            (e.x - el.x).abs() + (e.y - el.y).abs() + (e.w - el.w).abs() + (e.h - el.h).abs()
                        })
                    })
                    .flatten()
            })
            .cloned()
            .ok_or("stale_target")?;
        Ok((current, m))
    }

    fn run_element(&mut self, c: &WireCommand, line: &Line) -> Result<Value, String> {
        let target = self.binding().ok_or("no_target_app")?;
        let n = match line {
            Line::PressElement { n } | Line::TypeElement { n, .. } | Line::FocusElement { n } => *n,
            _ => unreachable!(),
        };
        let (current, m) = self.resolve_element(c, n)?;
        let action = match line {
            Line::PressElement { .. } => AxAction::Press,
            Line::FocusElement { .. } => AxAction::Focus,
            Line::TypeElement { text, .. } => AxAction::Insert(text.clone()),
            _ => unreachable!(),
        };
        if current.enabled == Some(false) && action != AxAction::Focus {
            return Err("element_disabled".into());
        }
        // Background mode must not steal foreground focus (#747): a Focus
        // action (or Press on a text field, which focuses) is refused
        // recoverably so the planner can use coordinates or ask for Drive.
        // Dry-run above already planned it without posting anything.
        if self.cfg.mode == Mode::Background
            && (matches!(action, AxAction::Focus)
                || (matches!(action, AxAction::Press)
                    && matches!(current.role.as_str(), "field" | "combobox" | "document")))
        {
            return Err(
                "background_focus: focusing would steal the foreground in Background mode; use coordinates or Drive mode"
                    .into(),
            );
        }
        let read_back = json!({ "role": current.role, "title": current.title, "label": current.label });
        if self.cfg.mode == Mode::DryRun {
            let verb = match action {
                AxAction::Press => "press",
                AxAction::Focus => "focus",
                AxAction::Insert(_) => "insert",
            };
            return Ok(json!({ "via": "dry-run", "planned": [format!("ax {verb} #{n}")], "element": read_back }));
        }
        let ax_only = c.ax_only == Some(true);
        if ax_only
            && self.cfg.mode == Mode::Drive
            && let Some((front_pid, _)) = self.b.shell.frontmost_app()
            && front_pid != target.pid
        {
            return Err("ax_focus_failed: target app is not frontmost; nothing was clicked or typed".into());
        }
        let center = m.to_global(current.x + current.w / 2, current.y + current.h / 2);
        if let Ok((gx, gy)) = center {
            self.b.overlay.on_target_action(gx, gy);
        }
        let via = match self.b.ax.act_with_options(target, &current, &action, ax_only) {
            Ok(via) => via,
            Err(err) if self.cfg.mode == Mode::Drive && !ax_only && can_drive_element_fallback(&err) => {
                let (gx, gy) = center.map_err(|_| err)?;
                self.drive_element_fallback(target, gx, gy, &action)?
            }
            Err(err) => return Err(err),
        };
        Ok(json!({ "via": via, "element": read_back }))
    }

    fn drive_element_fallback(
        &mut self,
        target: TargetBinding,
        gx: f64,
        gy: f64,
        action: &AxAction,
    ) -> Result<&'static str, String> {
        let click = [
            PlannedEvent::MouseMove { x: gx, y: gy },
            PlannedEvent::MouseDown {
                button: lines::Button::Left,
            },
            PlannedEvent::MouseUp {
                button: lines::Button::Left,
            },
        ];
        let mut post = |events: &[PlannedEvent]| -> Result<&'static str, String> {
            self.b.input.post(events, self.cfg.mode, Some(target)).inspect_err(|_| {
                let released = self.release_input();
                if !released.is_empty() {
                    push_bounded(
                        &mut self.log,
                        format!("released after a failed post: {released:?}"),
                        MAX_LOG_ENTRIES,
                    );
                }
            })
        };
        let via = post(&click)?;
        if let AxAction::Insert(text) = action {
            std::thread::sleep(Duration::from_millis(25));
            return post(&[PlannedEvent::Unicode { text: text.clone() }]);
        }
        Ok(via)
    }

    /// Feed one user input event from the OS monitor. Esc twice stops the
    /// session for good; other user input NACKs what is in flight.
    ///
    /// Takeover follows the macOS client: it applies while commands are in
    /// flight or the agent holds a key or button, and not in background or
    /// guide mode (the user keeps working elsewhere there). Esc twice applies
    /// in every mode. Both let go of whatever the agent holds.
    pub fn on_user_event(&mut self, e: UserEvent) -> Result<Decision, String> {
        if let safety::UserEventKind::KeyDown { escape: true } = e.kind
            && e.tag != safety::EVENT_TAG
        {
            self.b.audio.stop_speaking();
            self.b.overlay.clear_drawings(true);
            self.poll_overlay()?;
        }
        let interrupts = !matches!(self.cfg.mode, Mode::Background | Mode::Guide);
        let busy = interrupts && (!self.queue.is_empty() || !self.b.input.held().is_empty());
        let d = self.arbiter.observe(e, busy);
        let scope = match d {
            Decision::Ignore => return Ok(d),
            Decision::Interrupt => NackScope::UserInput,
            Decision::KillAll => {
                self.stopped = true;
                self.b.audio.stop_mic();
                self.b.audio.flush_voice();
                NackScope::Escape
            }
        };
        let released = self.release_input();
        self.wake = None;
        self.awaiting_yield = None;
        let cmd_ids: Vec<String> = self.queue.drain(..).map(|c| c.cmd_id).collect();
        let at = self.now();
        self.finished.extend(cmd_ids.iter().map(|id| CommandResult {
            cmd_id: id.clone(),
            ok: false,
            at,
            error: Some("bad_command: interrupted by the user".into()),
            observed: None,
        }));
        let nack = InputNack {
            scope,
            cmd_ids,
            released,
        };
        self.send(ev::INPUT_NACK, &nack)?;
        self.send_results()?;
        Ok(d)
    }

    /// `client.state` with the pointer and held keys. `frontmost` is the
    /// frontmost app instance; only the target's name is ever sent.
    pub fn send_state(
        &mut self,
        held: Vec<String>,
        pointer: Point,
        frontmost: Option<TargetBinding>,
    ) -> Result<(), String> {
        let frontmost_app = privacy::frontmost_for_wire(frontmost, &self.cfg.scope);
        let frontmost_bundle = if frontmost_app.is_some() {
            self.b.shell.frontmost_bundle().filter(|b| b.len() <= 255)
        } else {
            None
        };
        let ax_focus = self.b.ax.focused_element(self.binding()).map(|mut f| {
            if f.after_cmd.is_none() {
                f.after_cmd = self.last_ran_cmd.clone();
            }
            serde_json::to_value(f).expect("AxFocus serializes")
        });
        let (frames_held, frames_held_since) = match &self.frames_held {
            Some((why, since)) => (Some(why.clone()), Some(*since)),
            None => (None, None),
        };
        let state = ClientState {
            held,
            frontmost_app,
            frontmost_bundle,
            pointer,
            drive_consent: (self.cfg.mode == Mode::Drive).then_some(self.cfg.drive_consent),
            ax_focus,
            frames_held,
            frames_held_since,
            media: self.b.shell.media_state(),
        };
        self.send(ev::CLIENT_STATE, &state)
    }

    /// Publish `client.state` when held keys, frontmost app/bundle, ax_focus,
    /// frames_held, or coarse pointer (50 pt grid) changed, or when `force`.
    /// Private mode never sends another app's name or bundle id.
    pub fn publish_state(&mut self, pointer: Point, force: bool) -> Result<bool, String> {
        let held = self.b.input.held();
        let front = self.b.shell.frontmost_app();
        let (frontmost_app, frontmost_bundle) = match &self.cfg.scope {
            CaptureScope::Private { binding, name, .. } => {
                let is_target = front.as_ref().is_some_and(|(pid, _)| *pid == binding.pid)
                    && self.b.probe.start_time(binding.pid) == Some(binding.start_time);
                if is_target {
                    let bundle = self.b.shell.frontmost_bundle().filter(|b| b.len() <= 255);
                    (Some(name.clone()), bundle)
                } else {
                    (None, None)
                }
            }
            CaptureScope::FullScreen { .. } => {
                let name = front.map(|(_, n)| n);
                let bundle = if name.is_some() {
                    self.b.shell.frontmost_bundle().filter(|b| b.len() <= 255)
                } else {
                    None
                };
                (name, bundle)
            }
        };
        let ax_focus = self.b.ax.focused_element(self.binding()).map(|mut f| {
            if f.after_cmd.is_none() {
                f.after_cmd = self.last_ran_cmd.clone();
            }
            serde_json::to_value(f).expect("AxFocus serializes")
        });
        let (frames_held, frames_held_since) = match &self.frames_held {
            Some((why, since)) => (Some(why.clone()), Some(*since)),
            None => (None, None),
        };
        let state = ClientState {
            held,
            frontmost_app,
            frontmost_bundle,
            pointer: Point {
                x: pointer.x.round(),
                y: pointer.y.round(),
            },
            drive_consent: (self.cfg.mode == Mode::Drive).then_some(self.cfg.drive_consent),
            ax_focus,
            frames_held,
            frames_held_since,
            media: self.b.shell.media_state(),
        };
        let coarse = ClientState {
            pointer: Point {
                x: (pointer.x / 50.0).round() * 50.0,
                y: (pointer.y / 50.0).round() * 50.0,
            },
            ..state.clone()
        };
        if !force && self.last_state.as_ref() == Some(&coarse) {
            return Ok(false);
        }
        self.last_state = Some(coarse);
        self.send(ev::CLIENT_STATE, &state)?;
        Ok(true)
    }

    /// The CLI prints these once at exit, after releasing input.
    pub fn refusal_hints(&self) -> impl Iterator<Item = String> + '_ {
        self.refusals.iter().map(|r| format!("{}: {}", r.cmd_id, r.hint))
    }
}

fn can_drive_element_fallback(err: &str) -> bool {
    !matches!(
        err,
        "stale_target" | "element_disabled" | "no_target_app" | "off_target_element" | "background_focus"
    ) && !err.starts_with("background_focus:")
        && !err.starts_with("bad_command: secure text fields")
}

fn confirm_policy_decision(policy: ConfirmPolicy, stopped: bool) -> Option<bool> {
    if stopped {
        return Some(false);
    }
    match policy {
        ConfirmPolicy::Deny => Some(false),
        ConfirmPolicy::Approve => Some(true),
        ConfirmPolicy::Prompt => None,
    }
}

/// Exit, an error or a panic: never leave a key or button down.
impl<T: Transport> Drop for Client<T> {
    fn drop(&mut self) {
        let _ = self.release_input();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refusal_hint_needs_one_unambiguous_input_family() {
        use crate::lines::parse;
        use crate::plan::plan;
        let m = Mapping {
            region: [0.0, 0.0, 10.0, 10.0],
            frame: [10, 10],
        };
        let planned = |l: &str| plan(&parse(l).unwrap(), &m).unwrap();
        assert_eq!(refusal_hint(&planned("click 1 1")), Some(POINTER_REFUSAL_HINT));
        assert_eq!(refusal_hint(&planned(r#"type "x""#)), Some(KEYBOARD_REFUSAL_HINT));
        assert_eq!(refusal_hint(&planned("press a")), Some(KEYBOARD_REFUSAL_HINT));
        assert_eq!(refusal_hint(&planned("wait 10")), None, "sleeps only");
        assert_eq!(refusal_hint(&[]), None, "nothing to post");
        let mixed = [planned("click 1 1"), planned("press a")].concat();
        assert_eq!(refusal_hint(&mixed), None, "both families: no guess");
    }

    #[test]
    fn confirm_policy_approve_and_deny_bypass_overlay_prompt() {
        assert_eq!(confirm_policy_decision(ConfirmPolicy::Approve, false), Some(true));
        assert_eq!(confirm_policy_decision(ConfirmPolicy::Deny, false), Some(false));
        assert_eq!(confirm_policy_decision(ConfirmPolicy::Approve, true), Some(false));
        assert_eq!(confirm_policy_decision(ConfirmPolicy::Prompt, false), None);
    }

    #[test]
    fn drive_element_falls_back_to_pointer_click_and_handles_small_reflow() {
        use crate::backend::{Accessibility, Input};
        use crate::fakes::{self, FakeAccessibility, FakeInput};
        use crate::lines::Button;
        use crate::privacy::AxNode;
        use crate::transport::mem_pair;
        use std::cell::RefCell;
        use std::rc::Rc;

        struct ScriptedAx {
            inner: FakeAccessibility,
            err: Rc<RefCell<Option<String>>>,
        }
        impl Accessibility for ScriptedAx {
            fn tree(
                &mut self,
                target: TargetBinding,
                region: [f64; 4],
                frame: [u32; 2],
            ) -> Result<Vec<AxNode>, String> {
                self.inner.tree(target, region, frame)
            }
            fn act(
                &mut self,
                target: TargetBinding,
                element: &AxElement,
                action: &AxAction,
            ) -> Result<&'static str, String> {
                if let Some(e) = self.err.borrow().clone() {
                    return Err(e);
                }
                self.inner.act(target, element, action)
            }
        }

        type InputCalls = Rc<RefCell<Vec<(Vec<PlannedEvent>, Mode, Option<TargetBinding>)>>>;

        struct RecordingInput {
            inner: FakeInput,
            calls: InputCalls,
        }
        impl Input for RecordingInput {
            fn name(&self) -> &'static str {
                self.inner.name()
            }
            fn post(
                &mut self,
                events: &[PlannedEvent],
                mode: Mode,
                target: Option<TargetBinding>,
            ) -> Result<&'static str, String> {
                self.calls.borrow_mut().push((events.to_vec(), mode, target));
                self.inner.post(events, mode, target)
            }
            fn held(&self) -> Vec<String> {
                self.inner.held()
            }
            fn release_all(&mut self) -> Result<Vec<String>, String> {
                self.inner.release_all()
            }
            fn let_go(&mut self) -> Result<Vec<String>, String> {
                self.inner.let_go()
            }
        }

        let target = TargetBinding {
            pid: 4242,
            start_time: 1,
        };
        let (client_end, mut brain_end) = mem_pair();
        let (mut backends, h) = fakes::backends(Some(target));
        let ax_err = Rc::new(RefCell::new(Some(
            "bad_command: element has no press action".to_string(),
        )));
        backends.ax = Box::new(ScriptedAx {
            inner: FakeAccessibility {
                tree: h.tree.clone(),
                acted: h.acted.clone(),
                reads: h.ax_reads.clone(),
                fail_ax_focus: h.fail_ax_focus.clone(),
                focused: h.focused.clone(),
            },
            err: ax_err.clone(),
        });
        let input_calls = Rc::new(RefCell::new(Vec::new()));
        backends.input = Box::new(RecordingInput {
            inner: FakeInput {
                posted: h.posted.clone(),
                held: h.held.clone(),
                released: h.released.clone(),
                fail_after: h.fail_after.clone(),
            },
            calls: input_calls.clone(),
        });
        *h.tree.borrow_mut() = vec![
            AxNode {
                role: "link".into(),
                title: Some("Video card".into()),
                enabled: true,
                owner: Some(target),
                rect: [200, 100, 100, 60],
                ..Default::default()
            },
            AxNode {
                role: "field".into(),
                title: Some("Search".into()),
                enabled: true,
                owner: Some(target),
                rect: [200, 200, 200, 40],
                ..Default::default()
            },
        ];

        let mut cfg = ClientConfig::new("voxis-windows/0.1");
        cfg.mode = Mode::Drive;
        cfg.drive_consent = true;
        cfg.scope = CaptureScope::Private {
            display: 1,
            binding: target,
            name: "brave".into(),
        };
        let created = json!({"type": "session.created", "id": "b1", "session": "s1", "ts": 1.0, "data": {"session": "s1", "brain": "test"}});
        brain_end.send_text(created.to_string()).unwrap();
        let mut c = Client::new(cfg, client_end, backends);
        c.start(Duration::from_secs(1)).unwrap();
        let _ = brain_end.recv(Duration::from_millis(200)).unwrap(); // session.create
        assert!(c.capture_once().unwrap());
        while brain_end.recv(Duration::from_millis(20)).unwrap().is_some() {}

        let mut send_cmds = |c: &mut Client<_>, cmds: Value| {
            let msg =
                json!({"type": "computer.commands", "id": "b2", "session": "s1", "ts": 2.0, "data": {"cmds": cmds}});
            brain_end.send_text(msg.to_string()).unwrap();
            c.pump(Duration::from_millis(200)).unwrap();
            let Some(Incoming::Text(raw)) = brain_end.recv(Duration::from_millis(200)).unwrap() else {
                panic!("missing command results");
            };
            serde_json::from_str::<Value>(&raw).unwrap()["data"]["results"]
                .as_array()
                .unwrap()
                .clone()
        };

        // Press #1 & Focus #1 fall back to pointer click with Some(target); ax_only refuses cleanly.
        let r = send_cmds(
            &mut c,
            json!([
                {"cmd_id": "c1", "line": "press #1", "frame_seq": 1, "mode": "drive", "element": {"table": "t1", "n": 1}},
                {"cmd_id": "c2", "line": "focus #1", "frame_seq": 1, "mode": "drive", "element": {"table": "t1", "n": 1}},
                {"cmd_id": "c3", "line": "type #2 \"cats\"", "frame_seq": 1, "mode": "drive", "element": {"table": "t1", "n": 2}},
                {"cmd_id": "c4", "line": "press #1", "frame_seq": 1, "mode": "drive", "element": {"table": "t1", "n": 1}, "ax_only": true},
            ]),
        );
        assert_eq!(r[0]["ok"], json!(true), "{r:?}");
        assert_eq!(r[0]["observed"]["via"], json!("hid-events"));
        assert_eq!(r[1]["ok"], json!(true));
        assert_eq!(r[1]["observed"]["via"], json!("hid-events"));
        assert_eq!(r[2]["ok"], json!(true));
        assert_eq!(r[2]["observed"]["via"], json!("hid-events"));
        assert_eq!(r[3]["ok"], json!(false));
        assert!(r[3]["error"].as_str().unwrap().starts_with("ax_focus_failed"));

        let mapping = c.frames.back().unwrap().1;
        let (gx1, gy1) = mapping.to_global(250, 130).unwrap();
        let (gx2, gy2) = mapping.to_global(300, 220).unwrap();
        let calls = input_calls.borrow();
        assert_eq!(calls.len(), 4);
        assert_eq!(
            calls[0],
            (
                vec![
                    PlannedEvent::MouseMove { x: gx1, y: gy1 },
                    PlannedEvent::MouseDown { button: Button::Left },
                    PlannedEvent::MouseUp { button: Button::Left },
                ],
                Mode::Drive,
                Some(target),
            )
        );
        assert_eq!(calls[1].0, calls[0].0);
        assert_eq!(
            calls[2],
            (
                vec![
                    PlannedEvent::MouseMove { x: gx2, y: gy2 },
                    PlannedEvent::MouseDown { button: Button::Left },
                    PlannedEvent::MouseUp { button: Button::Left },
                ],
                Mode::Drive,
                Some(target),
            )
        );
        assert_eq!(
            calls[3],
            (
                vec![PlannedEvent::Unicode { text: "cats".into() }],
                Mode::Drive,
                Some(target)
            )
        );
        drop(calls);

        // Small page reflow (<= 8 px) resolves and clicks the updated element center; > 8 px is stale_target.
        *ax_err.borrow_mut() = Some("ax_focus_failed: no pattern".into());
        h.tree.borrow_mut()[0].rect = [206, 105, 100, 60];
        let r_reflow = send_cmds(
            &mut c,
            json!([{"cmd_id": "c5", "line": "press #1", "frame_seq": 1, "mode": "drive", "element": {"table": "t1", "n": 1}}]),
        );
        assert_eq!(r_reflow[0]["ok"], json!(true));
        let (gx_moved, gy_moved) = mapping.to_global(256, 135).unwrap();
        assert_eq!(
            input_calls.borrow().last().unwrap().0[0],
            PlannedEvent::MouseMove {
                x: gx_moved,
                y: gy_moved
            }
        );

        h.tree.borrow_mut()[0].rect = [220, 100, 100, 60];
        let r_stale = send_cmds(
            &mut c,
            json!([{"cmd_id": "c6", "line": "press #1", "frame_seq": 1, "mode": "drive", "element": {"table": "t1", "n": 1}}]),
        );
        assert_eq!(r_stale[0]["error"], json!("stale_target"));

        // Hard errors like off_target_element must never fall back to clicking.
        h.tree.borrow_mut()[0].rect = [200, 100, 100, 60];
        *ax_err.borrow_mut() = Some("off_target_element".into());
        let before = input_calls.borrow().len();
        let r_off = send_cmds(
            &mut c,
            json!([{"cmd_id": "c7", "line": "press #1", "frame_seq": 1, "mode": "drive", "element": {"table": "t1", "n": 1}}]),
        );
        assert_eq!(r_off[0]["error"], json!("off_target_element"));
        assert_eq!(input_calls.borrow().len(), before);
    }

    #[test]
    fn stop_task_sends_escape_nack_drains_queue_and_keeps_client_unlocked() {
        use crate::fakes;
        use crate::transport::{Incoming, mem_pair};

        let (ct, mut st) = mem_pair();
        let (backends, _) = fakes::backends(None);
        let mut cfg = ClientConfig::new("voxis-windows/0.1");
        cfg.mode = Mode::Drive;
        let created = json!({"type": "session.created", "id": "b1", "session": "s1", "ts": 1.0, "data": {"session": "s1", "brain": "test"}});
        st.send_text(created.to_string()).unwrap();
        let mut c = Client::new(cfg, ct, backends);
        c.start(Duration::from_secs(1)).unwrap();
        let _ = st.recv(Duration::from_millis(50)); // consume session.create
        let cmd: WireCommand = serde_json::from_value(json!({"cmd_id": "q1", "line": "wait 100"})).unwrap();
        c.queue.push_back(cmd);
        c.stop_task().unwrap();
        assert!(!c.stopped());
        assert!(c.queue.is_empty());

        let mut got = Vec::new();
        while let Ok(Some(Incoming::Text(s))) = st.recv(Duration::from_millis(50)) {
            got.push(serde_json::from_str::<Value>(&s).unwrap());
        }
        let nack = got
            .iter()
            .find(|v| v["type"] == json!(ev::INPUT_NACK))
            .expect("expected input.nack");
        assert_eq!(nack["data"]["scope"], json!("escape"));
        assert_eq!(nack["data"]["cmd_ids"], json!(["q1"]));
        let res = got
            .iter()
            .find(|v| v["type"] == json!(ev::COMMAND_RESULTS))
            .expect("expected command.results");
        assert_eq!(res["data"]["results"][0]["cmd_id"], json!("q1"));
        assert_eq!(res["data"]["results"][0]["ok"], json!(false));
    }
}
