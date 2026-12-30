//! The command lines the brain sends in `computer.commands`, the same grammar
//! as the Python and Swift parsers:
//!
//! ```text
//! move X Y            click X Y [left|right|middle] [xN]    double X Y
//! drag X1 Y1 X2 Y2    scroll X Y DX DY                       type "text"
//! press KEY[+KEY]     hold KEY | release KEY                 wait MS
//! press #N            type #N "text"                         focus #N
//! open "App, folder or URL"   copy X Y W H
//! box, highlight, circle, ellipse, line, arrow, stroke, step, label, card,
//! text, pen, marker, erase, clear, answer (x-draw, `ink ` prefix accepted)
//! inspect/say/done/note/task/point ...   (no input: acknowledged as noop)
//! ```
//!
//! The brain strips bullets, backticks and `click(...)` brackets, then sends
//! most lines as the model wrote them: `hotkey ctrl+t`, `click 10, 20` and
//! `type hello` arrive like that and must mean here what the brain checked.
//! Element lines always arrive in the form above.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Button {
    Left,
    Right,
    Middle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DrawShape {
    Box,
    Highlight,
    Circle,
    Ellipse,
    Line,
    Arrow,
    Stroke,
    Step,
    Label,
    Card,
    Text,
    Pen,
    Marker,
    Erase,
    Answer,
    Clear,
}

impl DrawShape {
    pub fn parse(verb: &str) -> Option<Self> {
        Some(match verb {
            "box" => DrawShape::Box,
            "highlight" => DrawShape::Highlight,
            "circle" => DrawShape::Circle,
            "ellipse" => DrawShape::Ellipse,
            "line" => DrawShape::Line,
            "arrow" => DrawShape::Arrow,
            "stroke" => DrawShape::Stroke,
            "step" => DrawShape::Step,
            "label" => DrawShape::Label,
            "card" => DrawShape::Card,
            "text" => DrawShape::Text,
            "pen" => DrawShape::Pen,
            "marker" => DrawShape::Marker,
            "erase" => DrawShape::Erase,
            "answer" => DrawShape::Answer,
            "clear" => DrawShape::Clear,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            DrawShape::Box => "box",
            DrawShape::Highlight => "highlight",
            DrawShape::Circle => "circle",
            DrawShape::Ellipse => "ellipse",
            DrawShape::Line => "line",
            DrawShape::Arrow => "arrow",
            DrawShape::Stroke => "stroke",
            DrawShape::Step => "step",
            DrawShape::Label => "label",
            DrawShape::Card => "card",
            DrawShape::Text => "text",
            DrawShape::Pen => "pen",
            DrawShape::Marker => "marker",
            DrawShape::Erase => "erase",
            DrawShape::Answer => "answer",
            DrawShape::Clear => "clear",
        }
    }

    pub fn takes_element(self) -> bool {
        matches!(
            self,
            DrawShape::Box
                | DrawShape::Highlight
                | DrawShape::Circle
                | DrawShape::Ellipse
                | DrawShape::Arrow
                | DrawShape::Step
                | DrawShape::Label
                | DrawShape::Card
                | DrawShape::Answer
        )
    }

    pub fn takes_label(self) -> bool {
        matches!(
            self,
            DrawShape::Box
                | DrawShape::Highlight
                | DrawShape::Circle
                | DrawShape::Ellipse
                | DrawShape::Arrow
                | DrawShape::Step
        )
    }

    pub fn needs_text(self) -> bool {
        matches!(
            self,
            DrawShape::Label | DrawShape::Card | DrawShape::Text | DrawShape::Answer
        )
    }

    pub fn takes_width(self) -> bool {
        matches!(
            self,
            DrawShape::Line
                | DrawShape::Arrow
                | DrawShape::Stroke
                | DrawShape::Pen
                | DrawShape::Marker
                | DrawShape::Box
                | DrawShape::Highlight
                | DrawShape::Circle
                | DrawShape::Ellipse
        )
    }

    pub fn takes_icon(self) -> bool {
        matches!(
            self,
            DrawShape::Label | DrawShape::Card | DrawShape::Step | DrawShape::Answer
        )
    }

    pub fn paced(self) -> bool {
        matches!(self, DrawShape::Stroke | DrawShape::Pen | DrawShape::Marker)
    }

    pub fn is_ink(self) -> bool {
        matches!(self, DrawShape::Pen | DrawShape::Marker)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DrawCommand {
    pub shape: DrawShape,
    pub nums: Vec<i64>,
    pub element: Option<u32>,
    pub step: Option<u32>,
    pub text: Option<String>,
    pub id: Option<String>,
    pub color: Option<String>,
    pub keep: bool,
    pub icon: Option<String>,
    pub width: Option<u32>,
    pub speed: Option<u32>,
    pub straight: bool,
}

impl DrawCommand {
    pub fn new(shape: DrawShape) -> Self {
        DrawCommand {
            shape,
            nums: Vec::new(),
            element: None,
            step: None,
            text: None,
            id: None,
            color: None,
            keep: false,
            icon: None,
            width: None,
            speed: None,
            straight: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Line {
    Move {
        x: i64,
        y: i64,
    },
    Click {
        x: i64,
        y: i64,
        button: Button,
        count: u32,
    },
    Double {
        x: i64,
        y: i64,
    },
    Drag {
        x1: i64,
        y1: i64,
        x2: i64,
        y2: i64,
    },
    Scroll {
        x: i64,
        y: i64,
        dx: i64,
        dy: i64,
    },
    Type {
        text: String,
    },
    Press {
        keys: Vec<String>,
    },
    Hold {
        key: String,
    },
    Release {
        key: String,
    },
    Wait {
        ms: u64,
    },
    PressElement {
        n: u32,
    },
    TypeElement {
        n: u32,
        text: String,
    },
    FocusElement {
        n: u32,
    },
    /// Open or bring forward an app, folder, or link by name. Posts no input
    /// events, but it acts.
    Open {
        target: String,
    },
    /// Copy a cut region of the screenshot to the clipboard as PNG. Posts no
    /// input events, but it acts (refused in Guide).
    Copy {
        x: i64,
        y: i64,
        w: i64,
        h: i64,
    },
    /// A drawing, ink mark, erase, clear, or answer card on the overlay. Never acts.
    Draw(DrawCommand),
    /// say, done, note, task, inspect, point (or v1 draw when `draw` is off): nothing is posted.
    NoInput {
        verb: String,
    },
}

pub const MAX_TYPE_CHARS: usize = 2_000;
pub const MAX_WAIT_MS: u64 = 10_000;
pub const MAX_OPEN_CHARS: usize = 200;
pub const MIN_COPY_PX: i64 = 8;

pub const MAX_DRAW_LABEL: usize = 120;
pub const MAX_DRAW_TEXT: usize = 120;
pub const MAX_DRAW_CARD: usize = 600;
pub const MAX_DRAW_ANSWER: usize = 4_000;
pub const MAX_STROKE_POINTS: usize = 48;
pub const MAX_INK_MOVES: usize = 64;
pub const MAX_DRAW_STEP: i64 = 99;
pub const MAX_DRAW_WIDTH: i64 = 24;
pub const MIN_DRAW_SPEED: i64 = 50;
pub const MAX_DRAW_SPEED: i64 = 4_000;
pub const MIN_DRAW_ALPHA: u8 = 0x40;
pub const DRAW_COLORS: [&str; 15] = [
    "red", "orange", "yellow", "green", "mint", "teal", "cyan", "blue", "indigo", "purple", "pink", "brown", "gray",
    "white", "black",
];
pub const REFUSED_DRAW_ICONS: [&str; 2] = ["apple.logo", "applelogo"];

impl Line {
    pub fn element(&self) -> Option<u32> {
        match self {
            Line::PressElement { n } | Line::TypeElement { n, .. } | Line::FocusElement { n } => Some(*n),
            Line::Draw(d) => d.element,
            _ => None,
        }
    }
    pub fn is_element(&self) -> bool {
        self.element().is_some()
    }
    /// The frame-pixel point a pointer line acts on (first point for drag).
    pub fn point(&self) -> Option<(i64, i64)> {
        match *self {
            Line::Move { x, y } | Line::Click { x, y, .. } | Line::Double { x, y } | Line::Scroll { x, y, .. } => {
                Some((x, y))
            }
            Line::Drag { x1, y1, .. } => Some((x1, y1)),
            _ => None,
        }
    }
    pub fn posts_input(&self) -> bool {
        !matches!(self, Line::NoInput { .. } | Line::Wait { .. } | Line::Draw(_))
    }
}

/// Arguments, separated by spaces or commas.
fn tokens(rest: &str) -> impl Iterator<Item = &str> {
    rest.split(|c: char| c.is_whitespace() || c == ',')
        .filter(|t| !t.is_empty())
}

/// A whole or decimal number in the i32 range, rounded half to even like the
/// Python and Swift parsers. No exponents.
fn int(tok: Option<&str>) -> Result<i64, String> {
    let t = tok.ok_or("missing number")?;
    let unsigned = t.strip_prefix('-').unwrap_or(t);
    let (whole, part) = unsigned.split_once('.').unwrap_or((unsigned, "0"));
    if [whole, part]
        .iter()
        .any(|s| s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()))
    {
        return Err("not a number".into());
    }
    let v = t.parse::<f64>().map_err(|_| "not a number")?;
    if !(i32::MIN as f64..=i32::MAX as f64).contains(&v) {
        return Err("number out of range".into());
    }
    Ok(v.round_ties_even() as i64)
}

/// `#N` and what follows it.
fn element_id(rest: &str) -> Result<(u32, &str), String> {
    let digits = rest.strip_prefix('#').ok_or("missing #N")?;
    let end = digits.find(|c: char| !c.is_ascii_digit()).unwrap_or(digits.len());
    let (n, tail) = digits.split_at(end);
    match n.parse::<u32>() {
        Ok(n) if (1..=100_000).contains(&n) && !tail.starts_with(is_word) => Ok((n, tail.trim())),
        _ => Err("bad element id".into()),
    }
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn is_quoted(s: &str) -> bool {
    s.len() >= 2 && s.starts_with(['"', '\'']) && s.chars().next() == s.chars().last()
}

/// The text of a line: quoted (`"` or `'`, with `\\ \" \' \n \t` escapes) or as
/// written. An unknown escape stays as it is, so the client types exactly the
/// text the brain checked.
fn unquote(s: &str) -> Result<String, String> {
    let s = s.trim();
    let Some(quote) = s.chars().next().filter(|c| matches!(c, '"' | '\'')) else {
        return Ok(s.into());
    };
    let mut escaped = false;
    let closed = s[1..].chars().any(|c| {
        let end = !escaped && c == quote;
        escaped = !escaped && c == '\\';
        end
    });
    if !closed {
        return Err("unterminated string".into());
    }
    if !is_quoted(s) {
        return Ok(s.into());
    }
    let mut out = String::new();
    let mut chars = s[1..s.len() - 1].chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some(c @ ('"' | '\'' | '\\')) => out.push(c),
            Some(c) => out.extend(['\\', c]),
            None => out.push('\\'),
        }
    }
    Ok(out)
}

fn typed(text: String) -> Result<String, String> {
    match text.chars().count() {
        0 => Err("type needs text".into()),
        n if n > MAX_TYPE_CHARS => Err("text too long".into()),
        _ => Ok(text),
    }
}

/// `cmd+shift+t`, `ctrl + t`, `cmd++` (cmd and "+").
fn combo(rest: &str) -> Result<Vec<String>, String> {
    if !rest.contains('+') {
        return Ok(vec![tokens(rest).next().ok_or("missing key")?.to_ascii_lowercase()]);
    }
    let text = rest.split_whitespace().collect::<String>().to_ascii_lowercase();
    let mut keys: Vec<String> = text.split('+').map(String::from).collect();
    if text.ends_with("++") {
        keys.truncate(keys.len() - 2);
        keys.push("+".into());
    }
    if keys.iter().any(String::is_empty) {
        return Err("empty key in combo".into());
    }
    Ok(keys)
}

/// Other names the brain accepts for a verb and sends on unchanged.
fn canonical(verb: &str) -> &str {
    match verb {
        "doubleclick" | "double_click" | "dblclick" => "double",
        "rightclick" | "right_click" => "click",
        "mouse_move" | "hover" => "move",
        "key" | "hotkey" | "keypress" => "press",
        "sleep" => "wait",
        "finish" => "done",
        "write" => "type",
        _ => canonical_draw(verb),
    }
}

fn canonical_draw(verb: &str) -> &str {
    match verb {
        "rect" | "rectangle" => "box",
        "oval" => "ellipse",
        "polyline" => "stroke",
        "highlighter" => "marker",
        "badge" => "step",
        "eraser" => "erase",
        "callout" => "card",
        v => v,
    }
}

/// True for the four v1 ink lines with no label, element, or options.
pub fn is_legacy_draw(cmd: &DrawCommand) -> bool {
    let no_opts = cmd.element.is_none()
        && cmd.step.is_none()
        && cmd.text.is_none()
        && cmd.id.is_none()
        && cmd.color.is_none()
        && !cmd.keep
        && cmd.icon.is_none()
        && cmd.width.is_none()
        && cmd.speed.is_none()
        && !cmd.straight;
    if !no_opts {
        return false;
    }
    match cmd.shape {
        DrawShape::Clear => cmd.nums.is_empty(),
        DrawShape::Circle => cmd.nums.len() == 3,
        DrawShape::Arrow | DrawShape::Highlight => cmd.nums.len() == 4,
        _ => false,
    }
}

fn is_word_char_ascii(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn word_boundary_before(bytes: &[u8], idx: usize) -> bool {
    if idx == 0 {
        true
    } else {
        !is_word_char_ascii(bytes[idx - 1])
    }
}

fn word_boundary_after(bytes: &[u8], end: usize) -> bool {
    if end >= bytes.len() {
        true
    } else {
        !is_word_char_ascii(bytes[end])
    }
}

fn match_secret_verb(lower: &str, idx: usize) -> Option<usize> {
    const VERBS: &[&str] = &[
        "re-enter", "read out", "reenter", "confirm", "provide", "what's", "what is", "submit", "enter", "input",
        "paste", "share", "write", "give", "send", "tell", "type", "say",
    ];
    let bytes = lower.as_bytes();
    if !word_boundary_before(bytes, idx) {
        return None;
    }
    let rest = &lower[idx..];
    for v in VERBS {
        if rest.starts_with(v) {
            let end = idx + v.len();
            if word_boundary_after(bytes, end) {
                return Some(end);
            }
        }
    }
    None
}

fn match_secret_noun(lower: &str, idx: usize) -> bool {
    const NOUNS: &[&str] = &[
        "authentication code",
        "verification code",
        "one-time code",
        "one time code",
        "security code",
        "passphrase",
        "login code",
        "password",
        "passcode",
        "2fa code",
        "sms code",
        "pin",
    ];
    let bytes = lower.as_bytes();
    if !word_boundary_before(bytes, idx) {
        return false;
    }
    let rest = &lower[idx..];
    for n in NOUNS {
        if rest.starts_with(n) {
            let end = idx + n.len();
            if bytes.get(end) == Some(&b's') && word_boundary_after(bytes, end + 1) {
                return true;
            }
            if word_boundary_after(bytes, end) {
                return true;
            }
        }
    }
    false
}

/// True when `text` asks the user for a password, PIN, or verification code.
/// Mirrors `draw.asks_for_secret` / `DrawParser.asksForSecret`.
pub fn asks_for_secret(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    let mut i = 0;
    while i < lower.len() {
        if let Some(after_verb) = match_secret_verb(&lower, i) {
            let tail = &lower[after_verb..];
            let mut chars = 0usize;
            for (rel_idx, ch) in tail.char_indices() {
                if ch == '.' || ch == '\n' {
                    break;
                }
                if match_secret_noun(&lower, after_verb + rel_idx) {
                    return true;
                }
                chars += 1;
                if chars > 30 {
                    break;
                }
            }
        }
        let step = lower[i..].chars().next().map_or(1, char::len_utf8);
        i += step;
    }
    false
}

/// Replace `[text](url)` with `text` and `<scheme:addr>` with `scheme:addr`.
/// Mirrors `draw.strip_links` / `DrawParser.stripLinks`.
pub fn strip_links(text: &str) -> String {
    // Pass 1: [text](url) -> text
    let mut pass1 = String::with_capacity(text.len());
    let mut i = 0;
    while i < text.len() {
        let rest = &text[i..];
        if rest.starts_with('[')
            && let Some(close_br) = rest[1..].find([']', '\n'])
            && rest[1 + close_br..].starts_with("](")
        {
            let label = &rest[1..1 + close_br];
            let after_paren = &rest[1 + close_br + 2..];
            if let Some(close_p) = after_paren.find([')', '\n'])
                && after_paren[close_p..].starts_with(')')
            {
                pass1.push_str(label);
                i += 1 + close_br + 2 + close_p + 1;
                continue;
            }
        }
        let ch = rest.chars().next().unwrap();
        pass1.push(ch);
        i += ch.len_utf8();
    }
    // Pass 2: <scheme:addr> -> scheme:addr
    let mut out = String::with_capacity(pass1.len());
    let mut j = 0;
    while j < pass1.len() {
        let rest = &pass1[j..];
        if let Some(inner) = rest.strip_prefix('<') {
            let bytes = inner.as_bytes();
            if bytes.first().is_some_and(u8::is_ascii_alphabetic) {
                let mut k = 1;
                while k < bytes.len() && (bytes[k].is_ascii_alphanumeric() || matches!(bytes[k], b'+' | b'.' | b'-')) {
                    k += 1;
                }
                if bytes.get(k) == Some(&b':') {
                    let after_colon = &inner[k + 1..];
                    if let Some(end_rel) = after_colon.find(|c: char| c == '>' || c.is_whitespace())
                        && after_colon[end_rel..].starts_with('>')
                    {
                        out.push_str(&inner[..k + 1 + end_rel]);
                        j += 1 + k + 1 + end_rel + 1;
                        continue;
                    }
                }
            }
        }
        let ch = rest.chars().next().unwrap();
        out.push(ch);
        j += ch.len_utf8();
    }
    out
}

fn draw_tokens(rest: &str) -> Result<Vec<String>, String> {
    let chars: Vec<char> = rest.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    loop {
        while i < chars.len() && (chars[i].is_whitespace() || chars[i] == ',') {
            i += 1;
        }
        if i >= chars.len() {
            return Ok(out);
        }
        let start = i;
        let q = chars[i];
        if q == '"' || q == '\'' {
            i += 1;
            loop {
                match chars.get(i) {
                    None => return Err("unterminated quoted string".into()),
                    Some(&c) if c == q => {
                        i += 1;
                        break;
                    }
                    Some('\\') => match chars.get(i + 1) {
                        Some(&n) if n != '\n' => i += 2,
                        _ => return Err("unterminated quoted string".into()),
                    },
                    Some(_) => i += 1,
                }
            }
        } else {
            while i < chars.len() && !(chars[i].is_whitespace() || matches!(chars[i], ',' | '"' | '\'')) {
                i += 1;
            }
        }
        out.push(chars[start..i].iter().collect());
    }
}

fn draw_needs(shape: DrawShape) -> &'static str {
    match shape {
        DrawShape::Box => "box needs X Y W H or #N",
        DrawShape::Highlight => "highlight needs X Y W H",
        DrawShape::Ellipse => "ellipse needs X Y W H or #N",
        DrawShape::Circle => "circle needs X Y R",
        DrawShape::Line => "line needs X1 Y1 X2 Y2",
        DrawShape::Arrow => "arrow needs X1 Y1 X2 Y2",
        DrawShape::Label => "label needs X Y \"text\" or #N \"text\"",
        DrawShape::Card => "card needs X Y \"text\" or #N \"text\"",
        DrawShape::Text => "text needs X Y \"text\"",
        DrawShape::Stroke => "stroke needs 2-48 points: X1 Y1 X2 Y2 ...",
        DrawShape::Pen => "pen needs X Y then moves DX DY",
        DrawShape::Marker => "marker needs X Y then moves DX DY",
        DrawShape::Step => "step needs K X Y or K #N",
        DrawShape::Erase => "erase needs @id or X Y W H",
        DrawShape::Answer => "answer needs \"text\" (answer \"...\", answer #N \"...\", answer X Y \"...\")",
        DrawShape::Clear => "clear takes no arguments",
    }
}

fn validate_draw_text(raw: &str, shape: DrawShape) -> Result<String, String> {
    let t = unquote(raw)?;
    let verb = shape.as_str();
    let cleaned = if matches!(shape, DrawShape::Card | DrawShape::Answer) {
        let limit = if shape == DrawShape::Card {
            MAX_DRAW_CARD
        } else {
            MAX_DRAW_ANSWER
        };
        let s = t.trim();
        if s.is_empty() {
            return Err(format!("{verb} needs text"));
        }
        if s.chars().count() > limit {
            return Err(format!("{verb} text longer than {limit} chars"));
        }
        if s.chars().any(|c| c.is_control() && c != '\n' && c != '\t') {
            return Err(format!("{verb} text has control characters"));
        }
        strip_links(s)
    } else {
        let s = t.split_whitespace().collect::<Vec<_>>().join(" ");
        let limit = if shape == DrawShape::Text {
            MAX_DRAW_TEXT
        } else {
            MAX_DRAW_LABEL
        };
        if shape.needs_text() && s.is_empty() {
            return Err(format!("{verb} needs text"));
        }
        if s.chars().count() > limit || s.chars().any(char::is_control) {
            return Err(format!("{verb} text must be 1-{limit} printable chars on one line"));
        }
        s
    };
    if asks_for_secret(&cleaned) {
        return Err(format!(
            "{verb} text asks for a password or code: Voxis never asks for one on screen"
        ));
    }
    Ok(cleaned)
}

fn parse_draw_id(name: &str) -> bool {
    let len = name.len();
    (1..=24).contains(&len)
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn parse_draw_options(cmd: &mut DrawCommand, opts: &[String]) -> Result<(), String> {
    let verb = cmd.shape.as_str();
    for o in opts {
        let (key_raw, eq, value) = match o.split_once('=') {
            Some((k, v)) => (k, true, v),
            None => (o.as_str(), false, ""),
        };
        let key = key_raw.to_ascii_lowercase();
        if o.starts_with('@') || (key == "id" && eq) {
            let name = o.strip_prefix('@').unwrap_or(value);
            if !parse_draw_id(name) {
                return Err(format!("bad id '{o}': 1-24 letters, digits, - or _"));
            }
            cmd.id = Some(name.to_string());
        } else if key == "keep" && !eq {
            cmd.keep = true;
        } else if key == "straight" && !eq && cmd.shape == DrawShape::Arrow {
            cmd.straight = true;
        } else if ((key == "color" || key == "colour") && eq) || (!eq && DRAW_COLORS.contains(&key.as_str())) {
            let c = if eq { value } else { key.as_str() };
            let low = c.to_ascii_lowercase();
            if DRAW_COLORS.contains(&low.as_str()) {
                cmd.color = Some(low);
            } else if let Some(hex) = low.strip_prefix('#')
                && (hex.len() == 6 || hex.len() == 8)
                && hex.bytes().all(|b| b.is_ascii_hexdigit())
            {
                if hex.len() == 8 && u8::from_str_radix(&hex[6..8], 16).unwrap_or(0) < MIN_DRAW_ALPHA {
                    return Err(format!(
                        "color '{c}' is nearly invisible: alpha at least {MIN_DRAW_ALPHA:02x}"
                    ));
                }
                cmd.color = Some(low);
            } else {
                return Err(format!(
                    "unknown color '{c}': use a name (red, orange, yellow, green, mint, teal...) or #RRGGBB"
                ));
            }
        } else if key == "icon" && eq && cmd.shape.takes_icon() {
            if !(1..=48).contains(&value.len()) || !value.bytes().all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'.'))
            {
                return Err(format!("bad icon '{value}': an SF Symbol name like star.fill"));
            }
            if REFUSED_DRAW_ICONS.contains(&value) {
                return Err(format!(
                    "icon '{value}' is not allowed: a drawing never wears the system's marks"
                ));
            }
            cmd.icon = Some(value.to_string());
        } else if key == "width" && eq && cmd.shape.takes_width() {
            let w = int(Some(value)).map_err(|_| format!("width must be 1-{MAX_DRAW_WIDTH}"))?;
            if !(1..=MAX_DRAW_WIDTH).contains(&w) {
                return Err(format!("width must be 1-{MAX_DRAW_WIDTH}"));
            }
            cmd.width = Some(w as u32);
        } else if key == "speed" && eq && cmd.shape.paced() {
            let s = match value.to_ascii_lowercase().as_str() {
                "slow" => Ok(300),
                "normal" => Ok(700),
                "fast" => Ok(1600),
                _ => int(Some(value)),
            }
            .map_err(|_| format!("speed must be slow, normal, fast or {MIN_DRAW_SPEED}-{MAX_DRAW_SPEED}"))?;
            if !(MIN_DRAW_SPEED..=MAX_DRAW_SPEED).contains(&s) {
                return Err(format!(
                    "speed must be slow, normal, fast or {MIN_DRAW_SPEED}-{MAX_DRAW_SPEED}"
                ));
            }
            cmd.speed = Some(s as u32);
        } else {
            return Err(format!("unknown {verb} option '{o}'"));
        }
    }
    Ok(())
}

fn parse_draw_element(tok: &str) -> Result<Option<u32>, String> {
    let Some(digits) = tok.strip_prefix('#') else {
        return Ok(None);
    };
    if !(1..=6).contains(&digits.len()) || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err("bad element id".into());
    }
    let n = digits.parse::<u32>().map_err(|_| "bad element id".to_string())?;
    if !(1..=100_000).contains(&n) {
        return Err(format!("no element #{n} in the table"));
    }
    Ok(Some(n))
}

fn parse_draw(shape: DrawShape, rest: &str) -> Result<DrawCommand, String> {
    if shape == DrawShape::Clear {
        return if rest.is_empty() {
            Ok(DrawCommand::new(DrawShape::Clear))
        } else {
            Err("clear takes no arguments".into())
        };
    }
    let mut toks = draw_tokens(rest)?;
    if shape == DrawShape::Answer
        && let Some(first) = toks.first_mut()
        && let Some(stripped) = first.strip_prefix(':')
    {
        *first = stripped.to_string();
        if first.is_empty() {
            toks.remove(0);
        }
    }
    let first = toks.first().map(String::as_str).unwrap_or("");
    let starts = !first.is_empty()
        && (int(Some(first)).is_ok()
            || parse_draw_element(first).is_ok_and(|o| o.is_some())
            || is_quoted(first)
            || (shape == DrawShape::Erase && first.starts_with('@')));
    if shape == DrawShape::Answer && !toks.is_empty() && !starts {
        let body = rest.trim_start_matches(':').trim();
        let escaped = body.replace('\\', "\\\\").replace('"', "\\\"");
        toks = vec![format!("\"{escaped}\"")];
    } else if !starts {
        return Err(draw_needs(shape).into());
    }

    let mut cmd = DrawCommand::new(shape);
    let mut i = 0;
    if shape == DrawShape::Step {
        let k = int(toks.first().map(String::as_str)).map_err(|_| draw_needs(DrawShape::Step).to_string())?;
        if !(1..=MAX_DRAW_STEP).contains(&k) {
            return Err(format!("step number must be 1-{MAX_DRAW_STEP}"));
        }
        cmd.step = Some(k as u32);
        i = 1;
    }

    let mut nums: Vec<i64> = Vec::new();
    if let Some(tok) = toks.get(i)
        && let Some(n) = parse_draw_element(tok)?
    {
        if !shape.takes_element() {
            return Err(format!("{} takes coordinates, not #N", shape.as_str()));
        }
        cmd.element = Some(n);
        i += 1;
    } else {
        while let Some(tok) = toks.get(i)
            && let Ok(v) = int(Some(tok.as_str()))
        {
            nums.push(v);
            i += 1;
        }
    }

    if let Some(tok) = toks.get(i)
        && is_quoted(tok)
    {
        if !shape.takes_label() && !shape.needs_text() {
            return Err(format!("{} takes no text", shape.as_str()));
        }
        let text = validate_draw_text(tok, shape)?;
        if !text.is_empty() {
            cmd.text = Some(text);
        }
        i += 1;
    }

    parse_draw_options(&mut cmd, &toks[i..])?;
    if shape.needs_text() && cmd.text.is_none() {
        return Err(draw_needs(shape).into());
    }

    if cmd.element.is_none() {
        let n = nums.len();
        let in_bounds = |x: i64, y: i64| x >= 0 && y >= 0;
        match shape {
            DrawShape::Box | DrawShape::Highlight | DrawShape::Ellipse => {
                if n != 4 {
                    return Err(draw_needs(shape).into());
                }
                if !in_bounds(nums[0], nums[1]) {
                    return Err(format!(
                        "{} corner {},{} outside screenshot",
                        shape.as_str(),
                        nums[0],
                        nums[1]
                    ));
                }
                if nums[2] <= 0 || nums[3] <= 0 {
                    return Err(format!("{} needs positive W H", shape.as_str()));
                }
            }
            DrawShape::Circle => {
                if n != 3 {
                    return Err(draw_needs(shape).into());
                }
                if !in_bounds(nums[0], nums[1]) {
                    return Err(format!("circle centre {},{} outside screenshot", nums[0], nums[1]));
                }
                if nums[2] <= 0 {
                    return Err("circle needs a positive R".into());
                }
            }
            DrawShape::Line | DrawShape::Arrow => {
                if n != 4 {
                    return Err(draw_needs(shape).into());
                }
                if !(in_bounds(nums[0], nums[1]) && in_bounds(nums[2], nums[3])) {
                    return Err(format!("{} point outside screenshot", shape.as_str()));
                }
                if (nums[0], nums[1]) == (nums[2], nums[3]) {
                    return Err(format!("{} needs two different points", shape.as_str()));
                }
            }
            DrawShape::Stroke => {
                if n % 2 != 0 || !(4..=2 * MAX_STROKE_POINTS).contains(&n) {
                    return Err(draw_needs(shape).into());
                }
                if nums.chunks_exact(2).any(|p| !in_bounds(p[0], p[1])) {
                    return Err("stroke point outside screenshot".into());
                }
            }
            DrawShape::Pen | DrawShape::Marker => {
                if n % 2 != 0 || !(4..=2 + 2 * MAX_INK_MOVES).contains(&n) {
                    return Err(format!(
                        "{} needs X Y then 1-{MAX_INK_MOVES} moves DX DY",
                        shape.as_str()
                    ));
                }
                let (mut cx, mut cy) = (nums[0], nums[1]);
                if !in_bounds(cx, cy) {
                    return Err(format!("{} start {cx},{cy} outside screenshot", shape.as_str()));
                }
                for m in nums[2..].chunks_exact(2) {
                    cx += m[0];
                    cy += m[1];
                    if !in_bounds(cx, cy) {
                        return Err(format!("{} runs outside screenshot at {cx},{cy}", shape.as_str()));
                    }
                }
            }
            DrawShape::Step | DrawShape::Label | DrawShape::Card | DrawShape::Text => {
                if n != 2 {
                    return Err(draw_needs(shape).into());
                }
                if !in_bounds(nums[0], nums[1]) {
                    return Err(format!("{} {},{} outside screenshot", shape.as_str(), nums[0], nums[1]));
                }
            }
            DrawShape::Erase => {
                let id_only = n == 0
                    && cmd.id.is_some()
                    && cmd.color.is_none()
                    && !cmd.keep
                    && cmd.icon.is_none()
                    && cmd.width.is_none()
                    && cmd.speed.is_none()
                    && !cmd.straight;
                let rect_only = n == 4
                    && cmd.id.is_none()
                    && cmd.color.is_none()
                    && !cmd.keep
                    && cmd.icon.is_none()
                    && cmd.width.is_none()
                    && cmd.speed.is_none()
                    && !cmd.straight;
                if !id_only && !rect_only {
                    return Err(draw_needs(DrawShape::Erase).into());
                }
                if rect_only {
                    if !in_bounds(nums[0], nums[1]) {
                        return Err(format!("erase corner {},{} outside screenshot", nums[0], nums[1]));
                    }
                    if nums[2] <= 0 || nums[3] <= 0 {
                        return Err("erase needs positive W H".into());
                    }
                }
            }
            DrawShape::Answer => {
                if n != 0 && n != 2 {
                    return Err(draw_needs(DrawShape::Answer).into());
                }
                if n == 2 && !in_bounds(nums[0], nums[1]) {
                    return Err(format!("answer {},{} outside screenshot", nums[0], nums[1]));
                }
            }
            DrawShape::Clear => unreachable!(),
        }
        cmd.nums = nums;
    }

    Ok(cmd)
}

pub fn parse(line: &str) -> Result<Line, String> {
    parse_with_draw(line, true)
}

pub fn parse_with_draw(line: &str, draw_enabled: bool) -> Result<Line, String> {
    let line = line.trim();
    let end = line
        .find(|c: char| !(c.is_ascii_alphabetic() || c == '_'))
        .unwrap_or(line.len());
    let (word, rest) = line.split_at(end);
    if rest.starts_with(is_word) {
        return Err(format!(
            "unknown verb {}",
            line.split_whitespace().next().unwrap_or_default()
        ));
    }
    let word = word.to_ascii_lowercase();
    let right = matches!(word.as_str(), "rightclick" | "right_click");
    let sub_low: String;
    let mut verb = canonical(&word);
    let mut rest = rest.trim();
    if verb == "ink" {
        let sub_end = rest
            .find(|c: char| !(c.is_ascii_alphabetic() || c == '_'))
            .unwrap_or(rest.len());
        let (sub_word, sub_rest) = rest.split_at(sub_end);
        if sub_word.is_empty() || sub_rest.starts_with(is_word) {
            return Err("ink needs a shape: box, circle, arrow, line, pen, clear...".into());
        }
        sub_low = sub_word.to_ascii_lowercase();
        let sub = canonical_draw(&sub_low);
        if DrawShape::parse(sub).is_none() {
            return Err("ink needs a shape: box, circle, arrow, line, pen, clear...".into());
        }
        verb = sub;
        rest = sub_rest.trim();
    }
    if let Some(shape) = DrawShape::parse(verb) {
        let cmd = parse_draw(shape, rest)?;
        if !draw_enabled {
            if is_legacy_draw(&cmd) {
                return Ok(Line::NoInput {
                    verb: shape.as_str().into(),
                });
            }
            return Err("draw capability is off".into());
        }
        return Ok(Line::Draw(cmd));
    }
    if verb == "focus" || (matches!(verb, "press" | "click" | "type") && rest.starts_with('#')) {
        return element(verb, right, rest);
    }
    let quoted = rest.strip_prefix(':').unwrap_or(rest); // `type: "text"` is accepted too
    let mut toks = tokens(rest);
    Ok(match verb {
        "move" => Line::Move {
            x: int(toks.next())?,
            y: int(toks.next())?,
        },
        "click" => {
            let (x, y) = (int(toks.next())?, int(toks.next())?);
            let mut button = if right { Button::Right } else { Button::Left };
            let mut count = 1;
            for t in toks {
                match t.to_ascii_lowercase().as_str() {
                    "left" => button = Button::Left,
                    "right" => button = Button::Right,
                    "middle" => button = Button::Middle,
                    "x1" => count = 1,
                    "x2" => count = 2,
                    "x3" => count = 3,
                    _ => return Err(format!("unknown click option {t}")),
                }
            }
            Line::Click { x, y, button, count }
        }
        "double" => Line::Double {
            x: int(toks.next())?,
            y: int(toks.next())?,
        },
        "drag" => Line::Drag {
            x1: int(toks.next())?,
            y1: int(toks.next())?,
            x2: int(toks.next())?,
            y2: int(toks.next())?,
        },
        "scroll" => Line::Scroll {
            x: int(toks.next())?,
            y: int(toks.next())?,
            dx: int(toks.next())?,
            dy: int(toks.next())?,
        },
        "copy" => {
            let x = int(toks.next())?;
            let y = int(toks.next())?;
            let w = int(toks.next())?;
            let h = int(toks.next())?;
            if w < MIN_COPY_PX || h < MIN_COPY_PX {
                return Err(format!("copy needs W and H of at least {MIN_COPY_PX}"));
            }
            if x < 0 || y < 0 {
                return Err("copy region starts outside screenshot".into());
            }
            Line::Copy { x, y, w, h }
        }
        "type" => Line::Type {
            text: typed(unquote(quoted)?)?,
        },
        "press" => Line::Press { keys: combo(rest)? },
        "hold" | "release" => {
            let mut key = toks.next().ok_or("missing key")?.to_ascii_lowercase();
            if key == "mouse" {
                // hold mouse [left|right|middle] / release mouse [...]: a button, left by default.
                let button = toks
                    .next()
                    .map(str::to_ascii_lowercase)
                    .unwrap_or_else(|| "left".into());
                if !matches!(button.as_str(), "left" | "right" | "middle") {
                    return Err(format!("unknown mouse button {button:?}"));
                }
                key = format!("mouse_{button}");
            }
            if verb == "hold" {
                Line::Hold { key }
            } else {
                Line::Release { key }
            }
        }
        "wait" => match int(toks.next())? {
            ms if (0..=MAX_WAIT_MS as i64).contains(&ms) => Line::Wait { ms: ms as u64 },
            _ => return Err("wait out of range".into()),
        },
        "open" => {
            let target = unquote(quoted)?;
            if target.trim().is_empty()
                || target.chars().count() > MAX_OPEN_CHARS
                || target.chars().any(char::is_control)
            {
                return Err("open needs an app or folder name".into());
            }
            Line::Open { target }
        }
        "inspect" | "say" | "done" | "note" | "task" | "point" => Line::NoInput { verb: verb.into() },
        "" => return Err("empty line".into()),
        other => return Err(format!("unknown verb {other}")),
    })
}

/// `press #N`, `click #N`, `type #N "text"`, `focus #N`.
fn element(verb: &str, right: bool, rest: &str) -> Result<Line, String> {
    let (n, tail) = element_id(rest)?;
    if verb == "type" {
        if !is_quoted(tail) {
            return Err("type #N needs quoted text".into());
        }
        return Ok(Line::TypeElement {
            n,
            text: typed(unquote(tail)?)?,
        });
    }
    if right || !tail.is_empty() {
        return Err(format!("{verb} #N takes no options"));
    }
    Ok(if verb == "focus" {
        Line::FocusElement { n }
    } else {
        Line::PressElement { n }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_demo_script_and_elements() {
        assert_eq!(parse("move 640 360").unwrap(), Line::Move { x: 640, y: 360 });
        assert_eq!(
            parse("click 640 360 right x2").unwrap(),
            Line::Click {
                x: 640,
                y: 360,
                button: Button::Right,
                count: 2
            }
        );
        assert_eq!(
            parse(r#"type "hello \"you\"\n""#).unwrap(),
            Line::Type {
                text: "hello \"you\"\n".into()
            }
        );
        assert_eq!(
            parse("press cmd+Space").unwrap(),
            Line::Press {
                keys: vec!["cmd".into(), "space".into()]
            }
        );
        assert_eq!(parse("press #3").unwrap(), Line::PressElement { n: 3 });
        assert_eq!(parse("click #3").unwrap(), Line::PressElement { n: 3 });
        assert_eq!(
            parse(r#"type #2 "Jev""#).unwrap(),
            Line::TypeElement {
                n: 2,
                text: "Jev".into()
            }
        );
        assert_eq!(parse("focus #9").unwrap(), Line::FocusElement { n: 9 });
        assert_eq!(
            parse(r#"say "This is a dry run.""#).unwrap(),
            Line::NoInput { verb: "say".into() }
        );
        assert_eq!(parse("drag 1 2 3 4").unwrap().point(), Some((1, 2)));
        assert_eq!(parse("hold Control").unwrap(), Line::Hold { key: "control".into() });
        assert_eq!(
            parse("hold mouse").unwrap(),
            Line::Hold {
                key: "mouse_left".into()
            }
        );
        assert_eq!(
            parse("hold mouse right").unwrap(),
            Line::Hold {
                key: "mouse_right".into()
            }
        );
        assert_eq!(
            parse("release mouse").unwrap(),
            Line::Release {
                key: "mouse_left".into()
            }
        );
        assert_eq!(parse("release all").unwrap(), Line::Release { key: "all".into() });
        assert!(parse("hold mouse sideways").is_err());
    }

    /// Lines the Python parser accepts and sends on unchanged.
    #[test]
    fn reads_lines_as_models_write_them() {
        let click = |x, y, button| Line::Click { x, y, button, count: 1 };
        assert_eq!(parse("CLICK 10, 20").unwrap(), click(10, 20, Button::Left));
        assert_eq!(parse("click 10.6 20.5").unwrap(), click(11, 20, Button::Left)); // half to even
        assert_eq!(parse("right_click 3 4").unwrap(), click(3, 4, Button::Right));
        assert_eq!(parse("double_click 3 4").unwrap(), Line::Double { x: 3, y: 4 });
        assert_eq!(parse("hover 3 4").unwrap(), Line::Move { x: 3, y: 4 });
        assert_eq!(parse("sleep 250 ms").unwrap(), Line::Wait { ms: 250 });
        for (line, keys) in [
            ("hotkey ctrl + t", ["ctrl", "t"]),
            ("press cmd++", ["cmd", "+"]),
            ("press cmd+,", ["cmd", ","]),
        ] {
            assert_eq!(
                parse(line).unwrap(),
                Line::Press {
                    keys: keys.map(String::from).into()
                },
                "{line}"
            );
        }
        for (line, text) in [
            ("type hello", "hello"),
            ("write 'hi'", "hi"),
            (r#"type: "a""#, "a"),
            (r#"type "it\'s""#, "it's"),
            (r#"type "C:\dir""#, r"C:\dir"),
            (r#"type "a" b"#, r#""a" b"#),
        ] {
            assert_eq!(parse(line).unwrap(), Line::Type { text: text.into() }, "{line}");
        }
    }

    #[test]
    fn parses_open() {
        let open = parse(r#"open "Notepad""#).unwrap();
        assert_eq!(
            open,
            Line::Open {
                target: "Notepad".into()
            }
        );
        assert!(open.posts_input(), "open acts, so the mode gate applies");
    }

    #[test]
    fn rejects_malformed_lines() {
        for bad in [
            "",
            "click",
            "click 1",
            "click 1 2 sideways",
            "click 1 2 x9",
            "click 1e3 2",
            "click1 2",
            r#"type "cut off"#,
            r#"type """#,
            "press",
            "press a++b",
            "press +",
            "focus 3",
            "press #0",
            "press #3 x2",
            "right_click #3",
            "type #2 hello",
            "hold mouse sideways",
            "wait 99999",
            "scroll 0 0 0 2147483648",
            r#"open """#,
            "open \"a\nb\"",
            "rm -rf /",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
        let long = format!("type \"{}\"", "a".repeat(MAX_TYPE_CHARS + 1));
        assert!(parse(&long).is_err());
    }

    #[test]
    fn parses_copy_and_validates_bounds() {
        assert_eq!(
            parse("copy 10 20 100 80").unwrap(),
            Line::Copy {
                x: 10,
                y: 20,
                w: 100,
                h: 80
            }
        );
        assert!(parse("copy 10 20 100 80").unwrap().posts_input());
        assert_eq!(parse("copy 10 20 100 80").unwrap().point(), None);
        assert!(parse("copy -1 0 20 20").is_err());
        assert!(parse("copy 0 0 7 20").is_err());
        assert!(parse("copy 0 0 20 7").is_err());
        assert!(parse("copy 0 0 20").is_err());
    }

    #[test]
    fn parses_full_draw_grammar_and_options() {
        let box_cmd = parse(r#"box 10 20 100 50 "Save" @b1 color=#ff9500cc width=4 keep"#).unwrap();
        assert!(!box_cmd.posts_input());
        assert!(!box_cmd.is_element());
        assert_eq!(
            box_cmd,
            Line::Draw(DrawCommand {
                shape: DrawShape::Box,
                nums: vec![10, 20, 100, 50],
                element: None,
                step: None,
                text: Some("Save".into()),
                id: Some("b1".into()),
                color: Some("#ff9500cc".into()),
                keep: true,
                icon: None,
                width: Some(4),
                speed: None,
                straight: false,
            })
        );

        let el_box = parse(r#"rect #3 "Target" blue"#).unwrap();
        assert!(el_box.is_element());
        assert_eq!(el_box.element(), Some(3));

        assert!(matches!(
            parse("highlight 1 2 30 40").unwrap(),
            Line::Draw(DrawCommand {
                shape: DrawShape::Highlight,
                ..
            })
        ));
        assert!(matches!(
            parse("circle 50 60 25").unwrap(),
            Line::Draw(DrawCommand {
                shape: DrawShape::Circle,
                ..
            })
        ));
        assert!(matches!(
            parse("oval #2 color=mint").unwrap(),
            Line::Draw(DrawCommand {
                shape: DrawShape::Ellipse,
                element: Some(2),
                ..
            })
        ));
        assert!(matches!(
            parse("line 0 0 100 200 width=2").unwrap(),
            Line::Draw(DrawCommand {
                shape: DrawShape::Line,
                ..
            })
        ));
        assert!(matches!(
            parse(r#"arrow 10 10 90 90 "Go" straight"#).unwrap(),
            Line::Draw(DrawCommand {
                shape: DrawShape::Arrow,
                straight: true,
                ..
            })
        ));
        assert!(matches!(
            parse("polyline 1 2 3 4 5 6 speed=fast").unwrap(),
            Line::Draw(DrawCommand {
                shape: DrawShape::Stroke,
                speed: Some(1600),
                ..
            })
        ));
        assert!(matches!(
            parse(r#"step 3 #4 "Next" icon=star.fill"#).unwrap(),
            Line::Draw(DrawCommand {
                shape: DrawShape::Step,
                step: Some(3),
                element: Some(4),
                ..
            })
        ));
        assert!(matches!(
            parse(r#"label 10 20 "Hello" icon=info.circle"#).unwrap(),
            Line::Draw(DrawCommand {
                shape: DrawShape::Label,
                ..
            })
        ));
        assert!(matches!(
            parse(r#"callout #5 "Line 1\n[Open](https://example.com)""#).unwrap(),
            Line::Draw(DrawCommand {
                shape: DrawShape::Card,
                text: Some(ref t),
                ..
            }) if t == "Line 1\nOpen"
        ));
        assert!(matches!(
            parse(r#"text 10 20 "Note""#).unwrap(),
            Line::Draw(DrawCommand {
                shape: DrawShape::Text,
                ..
            })
        ));
        assert!(matches!(
            parse("pen 10 10 5 5 -2 4 speed=slow width=3").unwrap(),
            Line::Draw(DrawCommand {
                shape: DrawShape::Pen,
                speed: Some(300),
                width: Some(3),
                ..
            })
        ));
        assert!(matches!(
            parse("highlighter 10 10 20 0 speed=normal").unwrap(),
            Line::Draw(DrawCommand {
                shape: DrawShape::Marker,
                speed: Some(700),
                ..
            })
        ));
        assert!(matches!(
            parse("erase @b1").unwrap(),
            Line::Draw(DrawCommand {
                shape: DrawShape::Erase,
                id: Some(ref id),
                ..
            }) if id == "b1"
        ));
        assert!(matches!(
            parse("eraser 10 10 50 50").unwrap(),
            Line::Draw(DrawCommand {
                shape: DrawShape::Erase,
                ..
            })
        ));
        assert!(matches!(
            parse("ink clear").unwrap(),
            Line::Draw(DrawCommand {
                shape: DrawShape::Clear,
                ..
            })
        ));
        assert!(matches!(
            parse(r#"answer "Visit [docs](https://a.test) or <https://b.test>""#).unwrap(),
            Line::Draw(DrawCommand {
                shape: DrawShape::Answer,
                text: Some(ref t),
                ..
            }) if t == "Visit docs or https://b.test"
        ));
        assert!(matches!(
            parse("answer: The button is at the top").unwrap(),
            Line::Draw(DrawCommand {
                shape: DrawShape::Answer,
                text: Some(ref t),
                ..
            }) if t == "The button is at the top"
        ));
    }

    #[test]
    fn draw_security_and_limits_reject_bad_lines() {
        assert!(parse(r#"label 10 20 "Enter your password""#).is_err());
        assert!(parse(r#"answer "Please type your 2FA code here""#).is_err());
        assert!(parse(r#"card 10 20 "Give me your PIN""#).is_err());
        assert!(parse(r#"label 10 20 "Hi" icon=apple.logo"#).is_err());
        assert!(parse(r#"label 10 20 "Hi" icon=applelogo"#).is_err());
        assert!(parse(r#"box 10 20 30 40 color=#ff000010"#).is_err()); // alpha < 0x40
        assert!(parse("step 0 10 20").is_err());
        assert!(parse("step 100 10 20").is_err());
        assert!(parse("box 10 20 30 40 width=25").is_err());
        assert!(parse("pen 10 10 5 5 speed=49").is_err());
        assert!(parse("pen 10 10 -20 0").is_err()); // runs negative
        assert!(parse("line 10 10 10 10").is_err()); // zero-length
        assert!(parse("text #1 \"bad\"").is_err()); // text takes coords only
        let too_many_pts = (0..49).map(|i| format!("{i} {i}")).collect::<Vec<_>>().join(" ");
        assert!(parse(&format!("stroke {too_many_pts}")).is_err());
        let too_many_moves = (0..65).map(|_| "1 0").collect::<Vec<_>>().join(" ");
        assert!(parse(&format!("pen 0 0 {too_many_moves}")).is_err());
        let long_ans = format!("answer \"{}\"", "a".repeat(MAX_DRAW_ANSWER + 1));
        assert!(parse(&long_ans).is_err());
        assert!(parse(&format!("answer \"{}\"", "a".repeat(MAX_DRAW_ANSWER))).is_ok());
    }

    #[test]
    fn disabled_draw_turns_legacy_v1_lines_into_noop_and_rejects_new_ones() {
        for (line, verb) in [
            ("circle 10 20 5", "circle"),
            ("arrow 1 2 30 40", "arrow"),
            ("highlight 10 20 30 40", "highlight"),
            ("clear", "clear"),
        ] {
            assert_eq!(
                parse_with_draw(line, false).unwrap(),
                Line::NoInput { verb: verb.into() },
                "{line}"
            );
            assert!(matches!(parse_with_draw(line, true).unwrap(), Line::Draw(_)));
        }
        assert!(parse_with_draw("box 10 20 30 40", false).is_err());
        assert!(parse_with_draw(r#"circle 10 20 5 "Click""#, false).is_err());
        assert!(parse_with_draw(r#"answer "Hello""#, false).is_err());
    }
}
