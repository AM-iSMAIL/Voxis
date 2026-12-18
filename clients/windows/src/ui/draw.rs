//! Pure `x-draw` geometry, `DrawBoard`, `AnswerBlock`, `Flight` Bezier curve,
//! and `BuddyModel` (8 states, `ConfirmPill` safety guards, `SpeechBubble`).
//! Mirrors `app/Sources/VoxisCore/DrawGeometry.swift`, `Flight.swift`,
//! `BuddyModel.swift`, and `DrawLayer.swift`.

use std::collections::BTreeMap;

use voxis_client_core::lines::{DrawCommand, DrawShape};
use voxis_client_core::plan::Mapping;
use voxis_client_core::protocol::{AxElement, DrawBy, DrawEvent, DrawKind, InkDraw, InkShape};

use super::theme::{BuddyState, Rgba, buddy, buddy::CursorSpeed};

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Point2 {
    pub x: f64,
    pub y: f64,
}

impl Point2 {
    pub const fn new(x: f64, y: f64) -> Self {
        Point2 { x, y }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Rect2 {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Rect2 {
    pub const fn new(x: f64, y: f64, w: f64, h: f64) -> Self {
        Rect2 { x, y, w, h }
    }

    pub fn min_x(self) -> f64 {
        self.x
    }
    pub fn min_y(self) -> f64 {
        self.y
    }
    pub fn max_x(self) -> f64 {
        self.x + self.w
    }
    pub fn max_y(self) -> f64 {
        self.y + self.h
    }
    pub fn mid_x(self) -> f64 {
        self.x + self.w * 0.5
    }
    pub fn mid_y(self) -> f64 {
        self.y + self.h * 0.5
    }

    pub fn inset_by(self, dx: f64, dy: f64) -> Self {
        Rect2 {
            x: self.x + dx,
            y: self.y + dy,
            w: (self.w - 2.0 * dx).max(0.0),
            h: (self.h - 2.0 * dy).max(0.0),
        }
    }

    pub fn expand_by(self, dx: f64, dy: f64) -> Self {
        Rect2 {
            x: self.x - dx,
            y: self.y - dy,
            w: self.w + 2.0 * dx,
            h: self.h + 2.0 * dy,
        }
    }

    pub fn offset_by(self, dx: f64, dy: f64) -> Self {
        Rect2 {
            x: self.x + dx,
            y: self.y + dy,
            w: self.w,
            h: self.h,
        }
    }

    pub fn contains(self, p: Point2) -> bool {
        p.x >= self.x && p.x <= self.max_x() && p.y >= self.y && p.y <= self.max_y()
    }

    pub fn intersects(self, other: Rect2) -> bool {
        self.x < other.max_x() && self.max_x() > other.x && self.y < other.max_y() && self.max_y() > other.y
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct DrawPlacement {
    pub rect: Rect2,
    pub points: Vec<Point2>,
    pub anchor: Point2,
}

impl DrawPlacement {
    pub fn with_rect(rect: Rect2) -> Self {
        DrawPlacement {
            rect,
            points: Vec::new(),
            anchor: Point2::new(rect.mid_x(), rect.max_y()),
        }
    }

    pub fn offset_by(&self, dx: f64, dy: f64) -> Self {
        DrawPlacement {
            rect: self.rect.offset_by(dx, dy),
            points: self.points.iter().map(|p| Point2::new(p.x + dx, p.y + dy)).collect(),
            anchor: Point2::new(self.anchor.x + dx, self.anchor.y + dy),
        }
    }
}

pub fn draw_color_rgba(name_or_hex: Option<&str>) -> Option<Rgba> {
    let raw = name_or_hex?.trim().to_ascii_lowercase();
    let named = match raw.as_str() {
        "red" => Some(0xFF3B30),
        "orange" => Some(0xFF9500),
        "yellow" => Some(0xFFCC00),
        "green" => Some(0x34C759),
        "mint" => Some(0x00C7BE),
        "teal" => Some(0x30B0C7),
        "cyan" => Some(0x32ADE6),
        "blue" => Some(0x007AFF),
        "indigo" => Some(0x5856D6),
        "purple" => Some(0xAF52DE),
        "pink" => Some(0xFF2D55),
        "brown" => Some(0xA2845E),
        "gray" => Some(0x8E8E93),
        "white" => Some(0xFFFFFF),
        "black" => Some(0x000000),
        _ => None,
    };
    if let Some(rgb) = named {
        return Some(Rgba::hex(rgb));
    }
    let hex = raw.strip_prefix('#')?;
    if hex.len() == 6 {
        let v = u32::from_str_radix(hex, 16).ok()?;
        return Some(Rgba::hex(v));
    }
    if hex.len() == 8 {
        let v = u32::from_str_radix(hex, 16).ok()?;
        let a = ((v & 0xFF) as u8).max(0x40);
        return Some(Rgba {
            r: ((v >> 24) & 0xFF) as u8,
            g: ((v >> 16) & 0xFF) as u8,
            b: ((v >> 8) & 0xFF) as u8,
            a,
        });
    }
    None
}

pub fn bounding(pts: &[Point2]) -> Rect2 {
    let Some(f) = pts.first() else {
        return Rect2::default();
    };
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (f.x, f.y, f.x, f.y);
    for p in &pts[1..] {
        min_x = min_x.min(p.x);
        min_y = min_y.min(p.y);
        max_x = max_x.max(p.x);
        max_y = max_y.max(p.y);
    }
    Rect2::new(min_x, min_y, max_x - min_x, max_y - min_y)
}

pub fn edge_point(r: Rect2, from: Point2, center: Point2) -> Point2 {
    let dx = from.x - center.x;
    let dy = from.y - center.y;
    if dx == 0.0 && dy == 0.0 {
        return center;
    }
    let tx = if dx == 0.0 {
        f64::INFINITY
    } else {
        (r.w * 0.5) / dx.abs()
    };
    let ty = if dy == 0.0 {
        f64::INFINITY
    } else {
        (r.h * 0.5) / dy.abs()
    };
    let t = tx.min(ty).min(1.0);
    Point2::new(center.x + dx * t, center.y + dy * t)
}

pub fn arrow_to_element(el: Rect2, bounds: Option<Rect2>, reach: f64) -> (Point2, Point2) {
    let c = Point2::new(el.mid_x(), el.mid_y());
    let dirs = [(-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)];
    let mut start = Point2::new(el.min_x() - reach, el.min_y() - reach * 0.6);
    for (dx, dy) in dirs {
        let sx = if dx < 0.0 { el.min_x() } else { el.max_x() } + dx * reach;
        let sy = if dy < 0.0 { el.min_y() } else { el.max_y() } + dy * reach * 0.6;
        let cand = Point2::new(sx, sy);
        if bounds.is_none_or(|b| b.inset_by(12.0, 12.0).contains(cand)) {
            start = cand;
            break;
        }
    }
    let end = edge_point(el.expand_by(6.0, 6.0), start, c);
    (start, end)
}

pub fn arrow_control(a: Point2, b: Point2, straight: bool) -> Option<Point2> {
    if straight {
        return None;
    }
    let dx = b.x - a.x;
    let dy = b.y - a.y;
    let d = dx.hypot(dy);
    if d <= 1.0 {
        return None;
    }
    let mut nx = -dy / d;
    let mut ny = dx / d;
    if ny > 0.0 || (ny == 0.0 && nx > 0.0) {
        nx = -nx;
        ny = -ny;
    }
    let bend = (d * 0.2).min(80.0);
    Some(Point2::new(
        (a.x + b.x) * 0.5 + nx * bend,
        (a.y + b.y) * 0.5 + ny * bend,
    ))
}

pub fn head_angle(a: Point2, b: Point2, control: Option<Point2>) -> f64 {
    let from = control.unwrap_or(a);
    (b.y - from.y).atan2(b.x - from.x)
}

pub fn head_corners(tip: Point2, angle: f64, size: f64) -> (Point2, Point2) {
    let spread = std::f64::consts::PI / 7.0;
    (
        Point2::new(
            tip.x - (angle - spread).cos() * size,
            tip.y - (angle - spread).sin() * size,
        ),
        Point2::new(
            tip.x - (angle + spread).cos() * size,
            tip.y - (angle + spread).sin() * size,
        ),
    )
}

pub fn place_draw(
    spec: &DrawCommand,
    mapping: Option<&Mapping>,
    element: Option<Rect2>,
    bounds: Option<Rect2>,
) -> Option<DrawPlacement> {
    if let Some(el) = element {
        let c = Point2::new(el.mid_x(), el.mid_y());
        return match spec.shape {
            DrawShape::Box | DrawShape::Highlight => Some(DrawPlacement::with_rect(el.expand_by(4.0, 4.0))),
            DrawShape::Ellipse => Some(DrawPlacement::with_rect(el.expand_by(10.0, 8.0))),
            DrawShape::Circle => {
                let r = el.w.hypot(el.h) * 0.5 + 4.0;
                Some(DrawPlacement::with_rect(Rect2::new(c.x - r, c.y - r, 2.0 * r, 2.0 * r)))
            }
            DrawShape::Arrow => {
                let (a, b) = arrow_to_element(el, bounds, 90.0);
                Some(DrawPlacement {
                    rect: bounding(&[a, b]),
                    points: vec![a, b],
                    anchor: a,
                })
            }
            DrawShape::Step => {
                let p = Point2::new(el.min_x() - 4.0, el.mid_y());
                Some(DrawPlacement {
                    rect: Rect2::new(p.x - 13.0, p.y - 13.0, 26.0, 26.0),
                    points: Vec::new(),
                    anchor: p,
                })
            }
            DrawShape::Label => Some(DrawPlacement {
                rect: el,
                points: Vec::new(),
                anchor: Point2::new(el.mid_x(), el.max_y() + 6.0),
            }),
            DrawShape::Card | DrawShape::Answer => Some(DrawPlacement {
                rect: el,
                points: Vec::new(),
                anchor: Point2::new(el.max_x() + 12.0, el.min_y()),
            }),
            _ => None,
        };
    }

    let n = &spec.nums;
    if spec.shape == DrawShape::Answer && n.is_empty() {
        return None;
    }
    let m = mapping?;
    let g = |x: i64, y: i64| -> Point2 {
        let sx = m.region[2] / m.frame[0].max(1) as f64;
        let sy = m.region[3] / m.frame[1].max(1) as f64;
        Point2::new(m.region[0] + (x as f64 + 0.5) * sx, m.region[1] + (y as f64 + 0.5) * sy)
    };
    let len = |dx: i64, dy: i64| -> (f64, f64) {
        let sx = m.region[2] / m.frame[0].max(1) as f64;
        let sy = m.region[3] / m.frame[1].max(1) as f64;
        (dx as f64 * sx, dy as f64 * sy)
    };

    match spec.shape {
        DrawShape::Box | DrawShape::Highlight | DrawShape::Ellipse | DrawShape::Erase => {
            if n.len() != 4 {
                return None;
            }
            let a = g(n[0], n[1]);
            let (w, h) = len(n[2], n[3]);
            let (hx, hy) = len(1, 1);
            Some(DrawPlacement::with_rect(Rect2::new(
                a.x - hx * 0.5,
                a.y - hy * 0.5,
                w,
                h,
            )))
        }
        DrawShape::Circle => {
            if n.len() != 3 {
                return None;
            }
            let c = g(n[0], n[1]);
            let r = (n[2] as f64) * m.region[2] / m.frame[0].max(1) as f64;
            Some(DrawPlacement::with_rect(Rect2::new(c.x - r, c.y - r, 2.0 * r, 2.0 * r)))
        }
        DrawShape::Line | DrawShape::Arrow => {
            if n.len() != 4 {
                return None;
            }
            let a = g(n[0], n[1]);
            let b = g(n[2], n[3]);
            Some(DrawPlacement {
                rect: bounding(&[a, b]),
                points: vec![a, b],
                anchor: a,
            })
        }
        DrawShape::Stroke => {
            let pts: Vec<Point2> = n.chunks_exact(2).map(|c| g(c[0], c[1])).collect();
            Some(DrawPlacement {
                rect: bounding(&pts),
                points: pts,
                anchor: Point2::default(),
            })
        }
        DrawShape::Pen | DrawShape::Marker => {
            if n.len() < 4 {
                return None;
            }
            let mut x = n[0];
            let mut y = n[1];
            let mut pts = vec![g(x, y)];
            for c in n[2..].chunks_exact(2) {
                x += c[0];
                y += c[1];
                pts.push(g(x, y));
            }
            Some(DrawPlacement {
                rect: bounding(&pts),
                points: pts,
                anchor: Point2::default(),
            })
        }
        DrawShape::Step | DrawShape::Label | DrawShape::Card | DrawShape::Text | DrawShape::Answer => {
            if n.len() != 2 {
                return None;
            }
            let p = g(n[0], n[1]);
            Some(DrawPlacement {
                rect: Rect2::new(p.x - 13.0, p.y - 13.0, 26.0, 26.0),
                points: Vec::new(),
                anchor: p,
            })
        }
        DrawShape::Clear => None,
    }
}

pub fn place_card(size: (f64, f64), anchor: Option<Rect2>, bounds: Rect2, margin: f64, top_inset: f64) -> Rect2 {
    let area = Rect2::new(
        bounds.x + margin,
        bounds.y + top_inset,
        (bounds.w - 2.0 * margin).max(size.0),
        (bounds.h - top_inset - margin).max(size.1),
    );
    let mut r = if let Some(a) = anchor {
        let right = Rect2::new(a.max_x() + 14.0, a.min_y(), size.0, size.1);
        let left = Rect2::new(a.min_x() - 14.0 - size.0, a.min_y(), size.0, size.1);
        let below = Rect2::new(a.min_x(), a.max_y() + 14.0, size.0, size.1);
        [right, left, below]
            .into_iter()
            .find(|cand| {
                area.contains(Point2::new(cand.min_x(), cand.min_y()))
                    && area.contains(Point2::new(cand.max_x(), cand.min_y()))
            })
            .unwrap_or(right)
    } else {
        Rect2::new(area.max_x() - size.0, area.min_y(), size.0, size.1)
    };
    r.x = r.x.max(area.min_x()).min((area.max_x() - size.0).max(area.min_x()));
    r.y = r.y.max(area.min_y()).min((area.max_y() - size.1).max(area.min_y()));
    r
}

pub struct SmoothSegment {
    pub c1: Point2,
    pub c2: Point2,
    pub end: Point2,
}

pub fn smooth_segments(pts: &[Point2]) -> Vec<SmoothSegment> {
    if pts.len() < 2 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(pts.len() - 1);
    for i in 0..pts.len() - 1 {
        let p0 = pts[i.saturating_sub(1)];
        let p1 = pts[i];
        let p2 = pts[i + 1];
        let p3 = pts[(i + 2).min(pts.len() - 1)];
        out.push(SmoothSegment {
            c1: Point2::new(p1.x + (p2.x - p0.x) / 6.0, p1.y + (p2.y - p0.y) / 6.0),
            c2: Point2::new(p2.x - (p3.x - p1.x) / 6.0, p2.y - (p3.y - p1.y) / 6.0),
            end: p2,
        });
    }
    out
}

pub fn polyline_length(pts: &[Point2]) -> f64 {
    pts.windows(2).map(|w| (w[1].x - w[0].x).hypot(w[1].y - w[0].y)).sum()
}

pub fn polyline_point_at(pts: &[Point2], fraction: f64) -> Option<Point2> {
    let first = *pts.first()?;
    let total = polyline_length(pts);
    if total <= 0.0 {
        return Some(first);
    }
    let mut left = fraction.clamp(0.0, 1.0) * total;
    for w in pts.windows(2) {
        let d = (w[1].x - w[0].x).hypot(w[1].y - w[0].y);
        if left <= d {
            let k = if d == 0.0 { 0.0 } else { left / d };
            return Some(Point2::new(
                w[0].x + (w[1].x - w[0].x) * k,
                w[0].y + (w[1].y - w[0].y) * k,
            ));
        }
        left -= d;
    }
    pts.last().copied()
}

pub fn polyline_duration(pts: &[Point2], speed: f64) -> f64 {
    (polyline_length(pts) / speed.max(1.0)).clamp(0.2, 6.0)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AnswerBlock {
    Heading { level: u8, text: String },
    Paragraph(String),
    Bullet(String),
    Numbered { n: u32, text: String },
    Code(String),
    Rule,
}

impl AnswerBlock {
    pub fn parse(text: &str) -> Vec<AnswerBlock> {
        let mut out = Vec::new();
        let mut para: Vec<String> = Vec::new();
        let mut code: Option<Vec<String>> = None;
        let flush = |para: &mut Vec<String>, out: &mut Vec<AnswerBlock>| {
            if !para.is_empty() {
                out.push(AnswerBlock::Paragraph(para.join(" ")));
                para.clear();
            }
        };
        for raw in text.replace("\r\n", "\n").lines() {
            let line = raw.trim();
            if line.starts_with("```") {
                if let Some(c) = code.take() {
                    out.push(AnswerBlock::Code(c.join("\n")));
                } else {
                    flush(&mut para, &mut out);
                    code = Some(Vec::new());
                }
                continue;
            }
            if let Some(c) = code.as_mut() {
                c.push(raw.to_string());
                continue;
            }
            if line.is_empty() {
                flush(&mut para, &mut out);
                continue;
            }
            let hashes = line.bytes().take_while(|&b| b == b'#').count();
            if (1..=3).contains(&hashes) && line[hashes..].starts_with(' ') {
                flush(&mut para, &mut out);
                out.push(AnswerBlock::Heading {
                    level: hashes as u8,
                    text: line[hashes..].trim().to_string(),
                });
            } else if line == "---" || line == "***" {
                flush(&mut para, &mut out);
                out.push(AnswerBlock::Rule);
            } else if let Some(rest) = line
                .strip_prefix("- ")
                .or_else(|| line.strip_prefix("* "))
                .or_else(|| line.strip_prefix("• "))
            {
                flush(&mut para, &mut out);
                out.push(AnswerBlock::Bullet(rest.trim().to_string()));
            } else if let Some((num_part, rest)) = line.split_once(". ").or_else(|| line.split_once(") "))
                && !num_part.is_empty()
                && num_part.len() <= 3
                && num_part.bytes().all(|b| b.is_ascii_digit())
            {
                flush(&mut para, &mut out);
                out.push(AnswerBlock::Numbered {
                    n: num_part.parse().unwrap_or(1),
                    text: rest.trim().to_string(),
                });
            } else {
                para.push(line.to_string());
            }
        }
        if let Some(c) = code {
            out.push(AnswerBlock::Code(c.join("\n")));
        }
        flush(&mut para, &mut out);
        out
    }
}

// ============================================================================
// DrawBoard & DrawItem
// ============================================================================

#[derive(Debug, Clone, PartialEq)]
pub struct DrawItem {
    pub id: String,
    pub spec: DrawCommand,
    pub place: DrawPlacement,
    pub start: f64,
    pub until: f64, // f64::INFINITY when kept or answer
    pub draw_time: f64,
    pub window: Option<isize>,
    pub on_element: bool,
    pub element: Option<AxElement>,
}

impl DrawItem {
    pub const FADE_IN: f64 = 0.15;
    pub const FADE_OUT: f64 = 0.8;

    pub fn new(
        id: String,
        spec: DrawCommand,
        place: DrawPlacement,
        start: f64,
        life: f64,
        draw_time: f64,
        window: Option<isize>,
    ) -> Self {
        let keep = spec.keep || spec.shape == DrawShape::Answer;
        DrawItem {
            id,
            spec,
            place,
            start,
            until: if keep { f64::INFINITY } else { start + draw_time + life },
            draw_time,
            window,
            on_element: false,
            element: None,
        }
    }

    pub fn is_keep(&self) -> bool {
        self.until.is_infinite()
    }

    pub fn is_card(&self) -> bool {
        matches!(self.spec.shape, DrawShape::Card | DrawShape::Answer)
    }

    pub fn color(&self, default_accent: Rgba) -> Rgba {
        draw_color_rgba(self.spec.color.as_deref()).unwrap_or(default_accent)
    }

    pub fn line_width(&self) -> f64 {
        if let Some(w) = self.spec.width {
            return w as f64;
        }
        match self.spec.shape {
            DrawShape::Marker => 16.0,
            DrawShape::Arrow | DrawShape::Stroke | DrawShape::Pen => 3.5,
            _ => 3.0,
        }
    }

    pub fn opacity(&self, t: f64) -> f64 {
        let in_k = ((t - self.start) / Self::FADE_IN).clamp(0.0, 1.0);
        let out_k = if self.until.is_infinite() {
            1.0
        } else {
            ((self.until + Self::FADE_OUT - t) / Self::FADE_OUT).clamp(0.0, 1.0)
        };
        in_k * out_k
    }

    pub fn progress(&self, t: f64, reduce_motion: bool) -> f64 {
        if reduce_motion || self.draw_time <= 0.0 {
            return 1.0;
        }
        let u = ((t - self.start) / self.draw_time).clamp(0.0, 1.0);
        if self.spec.shape.is_ink() || self.spec.shape == DrawShape::Stroke {
            u
        } else {
            1.0 - (1.0 - u).powi(3)
        }
    }

    pub fn gone(&self, t: f64) -> bool {
        !self.until.is_infinite() && t > self.until + Self::FADE_OUT
    }
}

#[derive(Debug, Clone, Default)]
pub struct DrawBoard {
    pub items: Vec<DrawItem>,
    pub paused: bool,
    pub max_on_screen: usize,
    pub max_kept: usize,
    pub hover_id: Option<String>,
    pub card_frames: BTreeMap<String, Rect2>,
    pub last_moved: BTreeMap<String, f64>,
    pub pending_events: Vec<DrawEvent>,
    next_id: u64,
}

impl DrawBoard {
    pub const MAX_ON_SCREEN: usize = 24;
    pub const MAX_KEPT: usize = 8;
    pub const MOVE_SETTLE_SECS: f64 = 0.5;

    pub fn new() -> Self {
        DrawBoard {
            items: Vec::new(),
            paused: false,
            max_on_screen: Self::MAX_ON_SCREEN,
            max_kept: Self::MAX_KEPT,
            hover_id: None,
            card_frames: BTreeMap::new(),
            last_moved: BTreeMap::new(),
            pending_events: Vec::new(),
            next_id: 0,
        }
    }

    pub fn alloc_id(&mut self) -> String {
        self.next_id += 1;
        format!("d{}", self.next_id)
    }

    pub fn kept_count(&self) -> usize {
        self.items.iter().filter(|i| i.is_keep()).count()
    }

    pub fn add(&mut self, item: DrawItem) -> Result<(), String> {
        if self.paused {
            return Err("draw_paused: the user turned drawing off".into());
        }
        if let Some(ref name) = item.spec.id
            && let Some(pos) = self
                .items
                .iter()
                .position(|i| i.spec.id.as_deref() == Some(name.as_str()))
        {
            let was_kept = self.items[pos].is_keep();
            if item.is_keep() && !was_kept && self.kept_count() >= self.max_kept {
                return Err(format!("draw_limit: at most {} kept drawings", self.max_kept));
            }
            self.items[pos] = item;
            return Ok(());
        }
        if item.is_keep() && self.kept_count() >= self.max_kept {
            return Err(format!(
                "draw_limit: at most {} kept drawings; erase some first",
                self.max_kept
            ));
        }
        while self.items.len() >= self.max_on_screen {
            let Some(idx) = self.items.iter().position(|i| !i.is_keep()) else {
                return Err(format!(
                    "draw_limit: {} drawings on screen; clear first",
                    self.max_on_screen
                ));
            };
            let evicted = self.items.remove(idx);
            self.forget(&evicted.id);
        }
        self.items.push(item);
        Ok(())
    }

    fn forget(&mut self, id: &str) {
        self.card_frames.remove(id);
        self.last_moved.remove(id);
        if self.hover_id.as_deref() == Some(id) {
            self.hover_id = None;
        }
    }

    pub fn erase_name(&mut self, name: &str) -> bool {
        if let Some(pos) = self.items.iter().position(|i| i.spec.id.as_deref() == Some(name)) {
            let removed = self.items.remove(pos);
            self.forget(&removed.id);
            return true;
        }
        false
    }

    pub fn erase_touching(&mut self, r: Rect2) -> usize {
        let mut gone = Vec::new();
        self.items.retain(|it| {
            let hits = it.place.rect.expand_by(2.0, 2.0).intersects(r) || r.contains(it.place.anchor);
            if hits {
                gone.push(it.id.clone());
            }
            !hits
        });
        let n = gone.len();
        for id in gone {
            self.forget(&id);
        }
        n
    }

    pub fn dismiss(&mut self, id: &str, by_user: bool) -> bool {
        let Some(pos) = self.items.iter().position(|i| i.id == id) else {
            return false;
        };
        let it = self.items.remove(pos);
        self.forget(id);
        self.pending_events.push(DrawEvent {
            kind: DrawKind::Dismissed,
            ids: it.spec.id.map(|n| vec![n]),
            by: Some(if by_user { DrawBy::User } else { DrawBy::Client }),
        });
        true
    }

    pub fn dismiss_window(&mut self, hwnd: isize, by_user: bool) -> usize {
        let mut gone_ids = Vec::new();
        let mut gone_names = Vec::new();
        self.items.retain(|it| {
            if it.window == Some(hwnd) {
                gone_ids.push(it.id.clone());
                if let Some(n) = &it.spec.id {
                    gone_names.push(n.clone());
                }
                false
            } else {
                true
            }
        });
        let count = gone_ids.len();
        if count > 0 {
            for id in gone_ids {
                self.forget(&id);
            }
            self.pending_events.push(DrawEvent {
                kind: DrawKind::Dismissed,
                ids: (!gone_names.is_empty()).then_some(gone_names),
                by: Some(if by_user { DrawBy::User } else { DrawBy::Client }),
            });
        }
        count
    }

    pub fn clear(&mut self, by_user: bool) -> usize {
        let n = self.items.len();
        if n == 0 {
            return 0;
        }
        let names: Vec<String> = self.items.iter().filter_map(|i| i.spec.id.clone()).collect();
        self.items.clear();
        self.card_frames.clear();
        self.last_moved.clear();
        self.hover_id = None;
        if by_user {
            self.pending_events.push(DrawEvent {
                kind: DrawKind::Cleared,
                ids: (!names.is_empty()).then_some(names),
                by: Some(DrawBy::User),
            });
        }
        n
    }

    pub fn set_paused(&mut self, on: bool) {
        if on == self.paused {
            return;
        }
        self.paused = on;
        if on {
            self.clear(false);
        }
        self.pending_events.push(DrawEvent {
            kind: if on { DrawKind::Paused } else { DrawKind::Resumed },
            ids: None,
            by: Some(DrawBy::User),
        });
    }

    pub fn move_window(&mut self, hwnd: isize, dx: f64, dy: f64, t: f64) {
        for it in &mut self.items {
            if it.window == Some(hwnd) && !it.on_element {
                it.place = it.place.offset_by(dx, dy);
                self.last_moved.insert(it.id.clone(), t);
            }
        }
    }

    pub fn tick(&mut self, t: f64) {
        if !self.last_moved.is_empty() {
            let mut settled = Vec::new();
            let live: Vec<String> = self.items.iter().map(|i| i.id.clone()).collect();
            self.last_moved.retain(|id, when| {
                if !live.contains(id) {
                    return false;
                }
                if t - *when >= Self::MOVE_SETTLE_SECS {
                    settled.push(id.clone());
                    return false;
                }
                true
            });
            if !settled.is_empty() {
                let names: Vec<String> = self
                    .items
                    .iter()
                    .filter(|i| settled.contains(&i.id))
                    .filter_map(|i| i.spec.id.clone())
                    .collect();
                let has_unnamed = self
                    .items
                    .iter()
                    .any(|i| settled.contains(&i.id) && i.spec.id.is_none());
                if !names.is_empty() {
                    self.pending_events.push(DrawEvent {
                        kind: DrawKind::Moved,
                        ids: Some(names),
                        by: Some(DrawBy::Client),
                    });
                }
                if has_unnamed {
                    self.pending_events.push(DrawEvent {
                        kind: DrawKind::Moved,
                        ids: None,
                        by: Some(DrawBy::Client),
                    });
                }
            }
        }
        let before = self.items.len();
        let mut expired = Vec::new();
        self.items.retain(|it| {
            if it.gone(t) {
                expired.push(it.id.clone());
                false
            } else {
                true
            }
        });
        if self.items.len() != before {
            for id in expired {
                self.forget(&id);
            }
        }
    }

    pub fn has_active_animation(&self, time: f64) -> bool {
        self.items.iter().any(|item| {
            let elapsed = time - item.start;
            let fading_in = elapsed < DrawItem::FADE_IN;
            let tracing = item.draw_time > 0.0 && elapsed < item.draw_time;
            let fading_out = !item.until.is_infinite() && time >= item.until && !item.gone(time);
            fading_in || tracing || fading_out
        })
    }

    pub fn add_legacy_ink(&mut self, ink: &InkDraw, now: f64, mapping: Option<&Mapping>) {
        if ink.shape == InkShape::Clear {
            self.clear(false);
            return;
        }
        let shape = match ink.shape {
            InkShape::Circle => DrawShape::Circle,
            InkShape::Rect => DrawShape::Box,
            InkShape::Arrow => DrawShape::Arrow,
            InkShape::Line => DrawShape::Line,
            InkShape::Text => DrawShape::Text,
            InkShape::Clear => DrawShape::Clear,
        };
        let mut cmd = DrawCommand::new(shape);
        cmd.color = ink.color.clone();
        let num = |k: &str| -> Option<i64> {
            ink.params
                .get(k)
                .and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f.round() as i64)))
        };
        match shape {
            DrawShape::Circle => {
                if let (Some(x), Some(y), Some(r)) = (num("x"), num("y"), num("r")) {
                    cmd.nums = vec![x, y, r];
                }
            }
            DrawShape::Box => {
                if let (Some(x), Some(y), Some(w), Some(h)) = (num("x"), num("y"), num("w"), num("h")) {
                    cmd.nums = vec![x, y, w, h];
                }
            }
            DrawShape::Arrow | DrawShape::Line => {
                if let (Some(x1), Some(y1), Some(x2), Some(y2)) = (num("x1"), num("y1"), num("x2"), num("y2")) {
                    cmd.nums = vec![x1, y1, x2, y2];
                }
            }
            DrawShape::Text => {
                if let (Some(x), Some(y)) = (num("x"), num("y")) {
                    cmd.nums = vec![x, y];
                }
                cmd.text = ink.params.get("text").and_then(|v| v.as_str()).map(str::to_string);
            }
            _ => {}
        }
        let place = place_draw(&cmd, mapping, None, None).unwrap_or_else(|| {
            if cmd.nums.len() >= 4 {
                DrawPlacement::with_rect(Rect2::new(
                    cmd.nums[0] as f64,
                    cmd.nums[1] as f64,
                    cmd.nums[2] as f64,
                    cmd.nums[3] as f64,
                ))
            } else if cmd.nums.len() >= 2 {
                let p = Point2::new(cmd.nums[0] as f64, cmd.nums[1] as f64);
                DrawPlacement {
                    rect: Rect2::new(p.x - 13.0, p.y - 13.0, 26.0, 26.0),
                    points: Vec::new(),
                    anchor: p,
                }
            } else {
                DrawPlacement::default()
            }
        });
        let life = ink
            .ttl_ms
            .map(|ms| (ms as f64 / 1000.0).max(0.5))
            .unwrap_or(buddy::GUIDE_INK_SECS);
        let id = self.alloc_id();
        let _ = self.add(DrawItem::new(id, cmd, place, now, life, 0.35, None));
    }
}

// ============================================================================
// Flight (Quadratic Bezier) & BuddyModel
// ============================================================================

#[derive(Debug, Clone, PartialEq)]
pub struct Flight {
    pub start: Point2,
    pub control: Point2,
    pub end: Point2,
    pub duration: f64,
    pub start_time: f64,
}

impl Flight {
    pub fn plan(s: Point2, t: Point2, time: f64, speed: CursorSpeed) -> Self {
        let dx = t.x - s.x;
        let dy = t.y - s.y;
        let d = dx.hypot(dy).max(0.001);
        let mid = Point2::new((s.x + t.x) * 0.5, (s.y + t.y) * 0.5);
        let mut nx = -dy / d;
        let mut ny = dx / d;
        if ny > 0.0 || (ny == 0.0 && nx > 0.0) {
            nx = -nx;
            ny = -ny;
        }
        let lift = buddy::arc_lift(d);
        let control = Point2::new(mid.x + nx * lift, mid.y + ny * lift);
        Flight {
            start: s,
            control,
            end: t,
            duration: buddy::flight_duration(d, speed),
            start_time: time,
        }
    }

    /// Minimum-jerk easing (`t^3 * (10 - 15*t + 6*t^2)`): zero velocity and acceleration at start and landing.
    pub fn ease_in_out_cubic(u: f64) -> f64 {
        let u = u.clamp(0.0, 1.0);
        u * u * u * (10.0 - 15.0 * u + 6.0 * u * u)
    }

    pub fn progress(&self, time: f64) -> f64 {
        ((time - self.start_time) / self.duration).clamp(0.0, 1.0)
    }

    pub fn finished(&self, time: f64) -> bool {
        time >= self.start_time + self.duration
    }

    pub fn point(&self, e: f64) -> Point2 {
        let a = (1.0 - e) * (1.0 - e);
        let b = 2.0 * (1.0 - e) * e;
        let c = e * e;
        Point2::new(
            a * self.start.x + b * self.control.x + c * self.end.x,
            a * self.start.y + b * self.control.y + c * self.end.y,
        )
    }

    pub fn tangent(&self, e: f64) -> Point2 {
        Point2::new(
            2.0 * (1.0 - e) * (self.control.x - self.start.x) + 2.0 * e * (self.end.x - self.control.x),
            2.0 * (1.0 - e) * (self.control.y - self.start.y) + 2.0 * e * (self.end.y - self.control.y),
        )
    }

    pub fn pose(&self, time: f64) -> (Point2, f64, f64) {
        let u = self.progress(time);
        let e = Self::ease_in_out_cubic(u);
        let tan = self.tangent(e);
        let mut angle = tan.y.atan2(tan.x) * 180.0 / std::f64::consts::PI + 135.0;
        while angle > 180.0 {
            angle -= 360.0;
        }
        while angle < -180.0 {
            angle += 360.0;
        }
        let w = (std::f64::consts::PI * u).sin();
        let tilt = (angle * w).clamp(-buddy::MAX_TILT, buddy::MAX_TILT);
        (self.point(e), tilt, 1.0 + 0.12 * w)
    }

    pub fn trail(&self, time: f64) -> Vec<TrailDot> {
        if self.finished(time) {
            return Vec::new();
        }
        let n = buddy::TRAIL_SAMPLES;
        let mut out = Vec::with_capacity(n);
        for i in 1..=n {
            let t = time - (i as f64) * buddy::TRAIL_STEP;
            if t <= self.start_time {
                break;
            }
            let k = (i - 1) as f64 / (n - 1) as f64;
            out.push(TrailDot {
                point: self.point(Self::ease_in_out_cubic(self.progress(t))),
                size: 7.0 - 6.0 * k,
                alpha: 0.45 * (1.0 - k),
            });
        }
        out
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct TrailDot {
    pub point: Point2,
    pub size: f64,
    pub alpha: f64,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct BuddyPose {
    pub tip: Point2,
    pub tilt: f64,
    pub scale: f64,
    pub breath: f64,
    pub trail: Vec<TrailDot>,
    pub shake: f64,
    pub time: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BubbleStyle {
    Transcript,
    Say,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Bubble {
    pub text: String,
    pub style: BubbleStyle,
    pub start: f64,
}

impl Bubble {
    pub fn visible_chars(&self, _time: f64) -> usize {
        self.text.chars().count()
    }

    pub fn opacity(&self, time: f64) -> f64 {
        if self.style != BubbleStyle::Say {
            return 1.0;
        }
        let typed = (0.022 * self.text.chars().count() as f64).min(0.9);
        let words = self.text.split_whitespace().count() as f64;
        let fade_start = self.start + typed + 3.0 + 0.04 * words;
        if time < fade_start {
            1.0
        } else {
            (1.0 - (time - fade_start) / 0.40).max(0.0)
        }
    }

    pub fn expired(&self, time: f64) -> bool {
        if self.style != BubbleStyle::Say {
            return false;
        }
        let typed = (0.022 * self.text.chars().count() as f64).min(0.9);
        let words = self.text.split_whitespace().count() as f64;
        time > self.start + typed + 3.0 + 0.04 * words + 0.40
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfirmSource {
    Click,
    Key,
    Accessibility,
    Program,
}

impl ConfirmSource {
    pub fn as_str(self) -> &'static str {
        match self {
            ConfirmSource::Click => "click",
            ConfirmSource::Key => "key",
            ConfirmSource::Accessibility => "accessibility action",
            ConfirmSource::Program => "program",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ConfirmState {
    pub id: String,
    pub summary: String,
    pub total: f64,
    pub start: f64,
    pub paused_for: f64,
    pub hover_start: Option<f64>,
}

impl ConfirmState {
    pub fn remaining(&self, time: f64) -> f64 {
        let hovering = self.hover_start.map(|h| (time - h).max(0.0)).unwrap_or(0.0);
        let paused = self.paused_for + hovering;
        (self.total - (time - self.start - paused)).max(0.0)
    }
}

#[derive(Debug, Clone)]
pub struct BuddyModel {
    pub state: BuddyState,
    pub label_text: String,
    pub pose: BuddyPose,
    pub bubble: Option<Bubble>,
    pub confirm: Option<ConfirmState>,
    pub mic_level: f64,
    pub raw_level: f64,
    pub visible: bool,
    pub follow_pointer: bool,
    pub reduce_motion: bool,
    pub cursor_speed: CursorSpeed,
    pub burst_start: Option<f64>,
    pub ripple: Option<(Point2, f64)>,
    pub previewing: bool,
    pub hold_until: Option<f64>,
    pub flight: Option<Flight>,
    pub trace_path: Option<(Vec<Point2>, f64, f64)>,
    pub velocity: Point2,
    pub last_advance: f64,
    pub last_state_change: f64,
    pub error_start: Option<f64>,
    pub state_reset: Option<f64>,
    pub flight_ripples: bool,
    pub confirm_replies: Vec<(String, bool)>,
    pub logs: Vec<String>,
    pub stop_requested: bool,
    pub posting_injected: bool,
}

impl Default for BuddyModel {
    fn default() -> Self {
        Self::new(Point2::new(200.0, 200.0))
    }
}

impl BuddyModel {
    pub fn new(initial_pointer: Point2) -> Self {
        let mut m = BuddyModel {
            state: BuddyState::Idle,
            label_text: String::new(),
            pose: BuddyPose {
                tip: Point2::new(
                    initial_pointer.x + buddy::REST_OFFSET_X,
                    initial_pointer.y + buddy::REST_OFFSET_Y,
                ),
                scale: 1.0,
                ..Default::default()
            },
            bubble: None,
            confirm: None,
            mic_level: 0.0,
            raw_level: 0.0,
            visible: true,
            follow_pointer: true,
            reduce_motion: false,
            cursor_speed: CursorSpeed::Normal,
            burst_start: None,
            ripple: None,
            previewing: false,
            hold_until: None,
            flight: None,
            trace_path: None,
            velocity: Point2::default(),
            last_advance: 0.0,
            last_state_change: 0.0,
            error_start: None,
            state_reset: None,
            flight_ripples: true,
            confirm_replies: Vec::new(),
            logs: Vec::new(),
            stop_requested: false,
            posting_injected: false,
        };
        m.pose.scale = 1.0;
        m
    }

    pub fn set_label(&mut self, label: &str, detail: Option<&str>, now: f64) {
        let s = BuddyState::from_label(label);
        let text = if s == BuddyState::Working {
            detail.unwrap_or(label).chars().take(28).collect()
        } else if s == BuddyState::Idle {
            String::new()
        } else {
            label.to_string()
        };
        self.set_state(s, Some(text), now);
    }

    pub fn set_state(&mut self, s: BuddyState, text: Option<String>, now: f64) {
        let changed = s != self.state;
        self.state = s;
        self.label_text = text.unwrap_or_else(|| s.word().to_string());
        if changed {
            self.last_state_change = now;
        }
        self.error_start = (s == BuddyState::Error).then_some(now);
        if s == BuddyState::Done {
            self.burst_start = Some(now);
        }
        self.state_reset = matches!(s, BuddyState::Error | BuddyState::Done).then_some(now + 4.0);
        if s != BuddyState::Waiting
            && let Some(c) = self.confirm.take()
        {
            self.cancel_preview(self.pose.tip, now);
            self.confirm_replies.push((c.id, false));
        }
    }

    pub fn say(&mut self, text: &str, now: f64) {
        self.bubble = Some(Bubble {
            text: text.to_string(),
            style: BubbleStyle::Say,
            start: now,
        });
    }

    pub fn transcript(&mut self, text: &str, now: f64) {
        self.bubble = Some(Bubble {
            text: text.to_string(),
            style: BubbleStyle::Transcript,
            start: now,
        });
    }

    pub fn request_confirm(&mut self, id: &str, summary: &str, countdown: f64, now: f64) {
        self.confirm = Some(ConfirmState {
            id: id.to_string(),
            summary: summary.to_string(),
            total: countdown.max(1.0),
            start: now,
            paused_for: 0.0,
            hover_start: None,
        });
        self.set_state(BuddyState::Waiting, Some("Waiting for you".into()), now);
    }

    pub fn approval_refusal(since_shown: f64, extra_info: usize, posting_injected: bool) -> Option<&'static str> {
        if since_shown < buddy::APPROVE_SETTLE_SECS {
            return Some("it came less than 0.5 s after the pill appeared");
        }
        if extra_info as i64 == voxis_client_core::safety::EVENT_TAG {
            return Some("the event was posted by Voxis (EVENT_TAG)");
        }
        if posting_injected {
            return Some("Voxis was posting input");
        }
        None
    }

    /// Answer confirmation pill. Note: `source == Key` is ONLY accepted for `approved == false` (Esc).
    /// No Return/Space shortcut may ever approve!
    pub fn answer_confirm(&mut self, approved: bool, source: ConfirmSource, extra_info: usize, now: f64) -> bool {
        let Some(c) = self.confirm.as_ref() else {
            return false;
        };
        if approved {
            if source == ConfirmSource::Key {
                self.logs.push(format!(
                    "confirmation {}: keyboard approval rejected (click only)",
                    c.id
                ));
                return false;
            }
            if let Some(why) = Self::approval_refusal(now - c.start, extra_info, self.posting_injected) {
                self.logs.push(format!(
                    "confirmation {}: approval by {} ignored: {why}",
                    c.id,
                    source.as_str()
                ));
                return false;
            }
            self.logs
                .push(format!("confirmation {} approved ({})", c.id, source.as_str()));
        }
        let id = self.confirm.take().unwrap().id;
        if !approved {
            self.cancel_preview(self.pose.tip, now);
        }
        self.confirm_replies.push((id, approved));
        self.set_state(
            if approved {
                BuddyState::Working
            } else {
                BuddyState::Idle
            },
            None,
            now,
        );
        true
    }

    pub fn hover_confirm(&mut self, inside: bool, now: f64) {
        let Some(c) = self.confirm.as_mut() else {
            return;
        };
        if inside && c.hover_start.is_none() {
            c.hover_start = Some(now);
        } else if !inside && let Some(h) = c.hover_start.take() {
            c.paused_for += (now - h).max(0.0);
        }
    }

    pub fn fly_to(&mut self, target: Point2, now: f64) {
        self.hold_until = None;
        self.previewing = false;
        self.flight_ripples = true;
        if self.reduce_motion {
            self.pose.tip = target;
            self.flight = None;
            return;
        }
        self.flight = Some(Flight::plan(self.pose.tip, target, now, self.cursor_speed));
    }

    pub fn preview_to(&mut self, target: Point2, now: f64) {
        self.fly_to(target, now);
        self.flight_ripples = false;
        self.previewing = true;
    }

    pub fn cancel_preview(&mut self, pointer: Point2, now: f64) {
        if !self.previewing {
            return;
        }
        self.previewing = false;
        self.hold_until = None;
        let home = Point2::new(pointer.x + buddy::REST_OFFSET_X, pointer.y + buddy::REST_OFFSET_Y);
        self.pose.trail.clear();
        self.pose.tilt = 0.0;
        self.pose.scale = 1.0;
        if self.reduce_motion {
            self.pose.tip = home;
            self.flight = None;
        } else {
            self.flight = Some(Flight::plan(self.pose.tip, home, now, self.cursor_speed));
        }
        self.flight_ripples = false;
    }

    pub fn trace(&mut self, points: Vec<Point2>, duration: f64, now: f64) {
        let Some(&first) = points.first() else {
            return;
        };
        if self.reduce_motion {
            return;
        }
        self.fly_to(first, now);
        let begin = self.flight.as_ref().map(|f| f.start_time + f.duration).unwrap_or(now) + 0.05;
        self.trace_path = Some((points, begin, duration));
        self.hold_until = Some(begin + duration + 1.5);
    }

    pub fn needs_active_timer(&self, board: &DrawBoard) -> bool {
        self.flight.is_some()
            || self.trace_path.is_some()
            || self.confirm.is_some()
            || self.ripple.is_some()
            || self.burst_start.is_some()
            || self.error_start.is_some()
            || self.velocity.x.abs() > 0.5
            || self.velocity.y.abs() > 0.5
            || board.has_active_animation(self.pose.time)
            || (self.visible && (self.follow_pointer || self.bubble.is_some()))
    }

    pub fn advance(&mut self, pointer: Point2, t: f64) {
        let dt = if self.last_advance == 0.0 {
            1.0 / 60.0
        } else {
            (t - self.last_advance).clamp(0.001, 0.05)
        };
        self.last_advance = t;
        self.pose.time = t;

        let tau = if self.raw_level > self.mic_level { 0.04 } else { 0.18 };
        let lv = self.mic_level + (self.raw_level - self.mic_level) * (1.0 - (-dt / tau).exp());
        if (lv - self.mic_level).abs() > 0.002 {
            self.mic_level = lv;
        }

        if let Some((pts, start, dur)) = self.trace_path.clone()
            && t >= start
            && self.flight.as_ref().is_none_or(|f| f.finished(t))
        {
            self.flight = None;
            let done = t >= start + dur;
            if let Some(pt) = if done {
                pts.last().copied()
            } else {
                polyline_point_at(&pts, (t - start) / dur.max(0.01))
            } {
                self.pose.tip = pt;
            }
            self.pose.trail.clear();
            self.pose.tilt = 0.0;
            self.pose.scale = 1.0;
            if done {
                self.trace_path = None;
            }
        } else if let Some(f) = self.flight.clone() {
            let (pt, tilt, scale) = f.pose(t);
            self.pose.tip = pt;
            self.pose.tilt = tilt;
            self.pose.scale = scale;
            self.pose.trail = f.trail(t);
            if f.finished(t) {
                self.flight = None;
                self.pose.trail.clear();
                self.pose.tilt = 0.0;
                self.pose.scale = 1.0;
                if self.flight_ripples {
                    self.ripple = Some((f.end, t));
                }
            }
        } else if self.follow_pointer
            && !matches!(self.state, BuddyState::Working | BuddyState::Waiting)
            && !self.hold_until.is_some_and(|h| t < h)
        {
            let target = Point2::new(pointer.x + buddy::REST_OFFSET_X, pointer.y + buddy::REST_OFFSET_Y);
            let k: f64 = 120.0;
            let damp = 2.0 * k.sqrt() * 0.72;
            let ax = k * (target.x - self.pose.tip.x) - damp * self.velocity.x;
            let ay = k * (target.y - self.pose.tip.y) - damp * self.velocity.y;
            self.velocity.x += ax * dt;
            self.velocity.y += ay * dt;
            self.pose.tip.x += self.velocity.x * dt;
            self.pose.tip.y += self.velocity.y * dt;
            self.pose.trail.clear();
        }

        if !self.reduce_motion && self.flight.is_none() && t - self.last_state_change > 2.0 {
            self.pose.breath = (1.0
                - (2.0 * std::f64::consts::PI * (t - self.last_state_change - 2.0) / buddy::BREATH_PERIOD).cos())
                * 0.5;
        } else {
            self.pose.breath = 0.0;
        }

        if let Some(e) = self.error_start
            && t - e < 0.4
            && !self.reduce_motion
        {
            self.pose.shake = 6.0 * ((t - e) / 0.4 * 3.0 * 2.0 * std::f64::consts::PI).sin() * (1.0 - (t - e) / 0.4);
        } else {
            self.pose.shake = 0.0;
        }

        if let Some(r) = self.state_reset
            && t > r
        {
            self.state_reset = None;
            self.set_state(BuddyState::Idle, Some(String::new()), t);
        }
        if self.bubble.as_ref().is_some_and(|b| b.expired(t)) {
            self.bubble = None;
        }
        if let Some(c) = self.confirm.as_ref()
            && c.remaining(t) <= 0.0
        {
            self.answer_confirm(false, ConfirmSource::Program, 0, t);
        }
        if let Some(h) = self.hold_until
            && t >= h
        {
            self.hold_until = None;
            self.velocity = Point2::default();
        }
        if self.ripple.is_some_and(|(_, rt)| t - rt > 0.6) {
            self.ripple = None;
        }
        if self.burst_start.is_some_and(|bt| t - bt > 0.7) {
            self.burst_start = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use voxis_client_core::safety::EVENT_TAG;

    #[test]
    fn confirm_pill_safety_guards_reject_early_injected_and_return_key() {
        let mut buddy = BuddyModel::default();
        buddy.request_confirm("c1", "Send email", 3.0, 10.0);
        // 1. Settle guard (< 0.5 s) rejects click
        assert!(!buddy.answer_confirm(true, ConfirmSource::Click, 0, 10.2));
        assert!(buddy.confirm.is_some());
        // 2. Return/Key approval ALWAYS rejected (Esc/Cancel only)
        assert!(!buddy.answer_confirm(true, ConfirmSource::Key, 0, 11.0));
        assert!(buddy.confirm.is_some());
        // 3. EVENT_TAG anti-self-click rejected
        assert!(!buddy.answer_confirm(true, ConfirmSource::Click, EVENT_TAG as usize, 11.0));
        assert!(buddy.confirm.is_some());
        // 4. Genuine user click after 0.5 s approves
        assert!(buddy.answer_confirm(true, ConfirmSource::Click, 0, 11.0));
        assert_eq!(buddy.confirm_replies, vec![("c1".into(), true)]);
    }

    #[test]
    fn confirm_pill_hover_pauses_countdown_and_esc_cancels() {
        let mut buddy = BuddyModel::default();
        buddy.request_confirm("c2", "Delete file", 3.0, 10.0);
        buddy.hover_confirm(true, 11.0);
        assert!((buddy.confirm.as_ref().unwrap().remaining(12.5) - 2.0).abs() < 0.001);
        buddy.hover_confirm(false, 12.5);
        assert!((buddy.confirm.as_ref().unwrap().remaining(12.5) - 2.0).abs() < 0.001);
        assert!(buddy.answer_confirm(false, ConfirmSource::Key, 0, 12.6));
        assert_eq!(buddy.confirm_replies, vec![("c2".into(), false)]);
    }

    #[test]
    fn draw_board_enforces_kept_limit_and_evicts_oldest_non_kept() {
        let mut board = DrawBoard::new();
        board.max_on_screen = 3;
        board.max_kept = 2;
        for i in 1..=4 {
            let mut cmd = DrawCommand::new(DrawShape::Box);
            cmd.id = Some(format!("b{i}"));
            cmd.keep = i <= 2;
            let item = DrawItem::new(format!("id{i}"), cmd, DrawPlacement::default(), 0.0, 6.0, 0.3, None);
            board.add(item).unwrap();
        }
        assert_eq!(board.items.len(), 3);
        assert_eq!(board.kept_count(), 2);
        // Adding a 3rd kept item must fail
        let mut cmd_k3 = DrawCommand::new(DrawShape::Box);
        cmd_k3.keep = true;
        let err = board
            .add(DrawItem::new(
                "k3".into(),
                cmd_k3,
                DrawPlacement::default(),
                0.0,
                6.0,
                0.3,
                None,
            ))
            .unwrap_err();
        assert!(err.contains("draw_limit"));
    }

    #[test]
    fn flight_arcs_upward_with_minimum_jerk_easing() {
        assert!((Flight::ease_in_out_cubic(0.0) - 0.0).abs() < 1e-9);
        assert!((Flight::ease_in_out_cubic(0.5) - 0.5).abs() < 1e-9);
        assert!((Flight::ease_in_out_cubic(1.0) - 1.0).abs() < 1e-9);
        // Zero jerk/slope near arrival (0.99 vs 1.0 delta << cubic).
        assert!((1.0 - Flight::ease_in_out_cubic(0.99)) < 0.002);
        let f = Flight::plan(
            Point2::new(100.0, 500.0),
            Point2::new(500.0, 500.0),
            1.0,
            CursorSpeed::Normal,
        );
        assert!(f.control.y < 500.0, "flight must arc upward (negative Y)");
        let (mid_pt, _tilt, scale) = f.pose(1.0 + f.duration * 0.5);
        assert!(mid_pt.y < 500.0);
        assert!(scale > 1.0);
    }

    #[test]
    fn draw_board_has_active_animation_only_during_fade_or_trace() {
        let mut board = DrawBoard::new();
        let mut arrow = DrawCommand::new(DrawShape::Arrow);
        arrow.keep = true;
        board
            .add(DrawItem::new(
                "a1".into(),
                arrow,
                DrawPlacement::default(),
                1.0,
                6.0,
                0.0,
                None,
            ))
            .unwrap();
        assert!(board.has_active_animation(1.05));
        assert!(!board.has_active_animation(1.20));

        let mut timed = DrawCommand::new(DrawShape::Box);
        timed.keep = false;
        board
            .add(DrawItem::new(
                "b1".into(),
                timed,
                DrawPlacement::default(),
                10.0,
                6.0,
                0.0,
                None,
            ))
            .unwrap();
        assert!(!board.has_active_animation(12.0));
        assert!(board.has_active_animation(16.2));
        assert!(!board.has_active_animation(16.9));
    }
}
